use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const BIN: &str = env!("CARGO_BIN_EXE_nvim-mcp");

const NEW_SKILLS: [&str; 10] = [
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
];

fn source_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("skills")
}

fn skill_names() -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(source_root())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "shared")
        .collect();
    names.sort();
    names
}

fn run(args: &[&str], cwd: &Path) -> Output {
    Command::new(BIN)
        .args(args)
        .current_dir(cwd)
        .env("HOME", cwd)
        .output()
        .expect("run nvim-mcp")
}

fn install(dir: &Path, extra: &[&str]) -> Output {
    let mut args = vec!["skills", "install", "--dir", dir.to_str().unwrap()];
    args.extend_from_slice(extra);
    run(&args, dir.parent().unwrap_or(Path::new(".")))
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn assert_ok(output: &Output) {
    assert!(
        output.status.success(),
        "status: {:?}\nstdout: {}\nstderr: {}",
        output.status,
        stdout(output),
        stderr(output)
    );
}

fn relative_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files.push(path.strip_prefix(root).unwrap().to_path_buf());
            }
        }
    }
    files.sort();
    files
}

fn expected_installed(skill: &str) -> Vec<(PathBuf, PathBuf)> {
    let source = source_root().join(skill);
    let mut files: Vec<(PathBuf, PathBuf)> = relative_files(&source)
        .into_iter()
        .map(|relative| (relative.clone(), source.join(relative)))
        .collect();
    if NEW_SKILLS.contains(&skill) {
        files.push((
            PathBuf::from("references/connection-safety.md"),
            source_root().join("shared").join("connection-safety.md"),
        ));
        files.push((
            PathBuf::from("references/connection-operations.md"),
            source_root()
                .join("shared")
                .join("connection-operations.md"),
        ));
    }
    if [
        "nvim-mcp",
        "nvim-debug",
        "nvim-plugin-dev",
        "nvim-performance",
    ]
    .contains(&skill)
    {
        files.push((
            PathBuf::from("references/interaction-state.md"),
            source_root().join("shared").join("interaction-state.md"),
        ));
    }
    if ["nvim-mcp", "nvim-debug", "nvim-config-fix"].contains(&skill) {
        files.push((
            PathBuf::from("references/authorized-repair.md"),
            source_root().join("shared").join("authorized-repair.md"),
        ));
    }
    if ["nvim-mcp", "nvim-debug"].contains(&skill) {
        files.push((
            PathBuf::from("references/async-execution.md"),
            source_root().join("shared").join("async-execution.md"),
        ));
    }
    if ["nvim-debug", "nvim-plugin-dev"].contains(&skill) {
        files.push((
            PathBuf::from("references/live-debug.md"),
            source_root().join("shared").join("live-debug.md"),
        ));
    }
    if [
        "nvim-debug",
        "nvim-plugin-dev",
        "nvim-config-fix",
        "nvim-performance",
        "nvim-lsp-debug",
    ]
    .contains(&skill)
    {
        files.push((
            PathBuf::from("references/lua-runtime-debug.md"),
            source_root().join("shared").join("lua-runtime-debug.md"),
        ));
    }
    if [
        "nvim-mcp",
        "nvim-debug",
        "nvim-plugin-dev",
        "nvim-theme-dev",
        "nvim-config-fix",
    ]
    .contains(&skill)
    {
        files.push((
            PathBuf::from("references/ui-automation.md"),
            source_root().join("shared").join("ui-automation.md"),
        ));
    }
    files
}

#[test]
fn full_install_is_byte_identical_in_a_directory_with_spaces_and_chinese() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("my skills 中文");
    assert_ok(&install(&target, &[]));

    let mut installed: Vec<_> = fs::read_dir(&target)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    installed.sort();
    assert_eq!(installed, skill_names());

    for skill in skill_names() {
        for (relative, source) in expected_installed(&skill) {
            let installed = target.join(&skill).join(&relative);
            assert!(installed.is_file(), "missing {}", installed.display());
            assert_eq!(
                fs::read(&installed).unwrap(),
                fs::read(&source).unwrap(),
                "{} differs from {}",
                installed.display(),
                source.display()
            );
        }
    }

    let nvim_context = fs::read_to_string(target.join("nvim-context").join("SKILL.md")).unwrap();
    assert!(nvim_context.contains("references/connection-safety.md"));
    assert!(target.join("nvim-mcp").join("references").is_dir());
    assert!(
        target
            .join("nvim-debug")
            .join("references")
            .join("symptoms.md")
            .is_file()
    );
    assert!(
        target
            .join("nvim-debug")
            .join("references")
            .join("live-debug.md")
            .is_file()
    );
    assert!(
        target
            .join("nvim-debug")
            .join("references")
            .join("lua-runtime-debug.md")
            .is_file()
    );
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
        assert!(
            target.join("nvim-plugin-dev").join(relative).is_file(),
            "missing nvim-plugin-dev/{relative}"
        );
    }
}

#[test]
fn single_and_multiple_installs_keep_other_skills_absent() {
    let temp = tempfile::TempDir::new().unwrap();
    let only = temp.path().join("only");
    let output = run(
        &[
            "skills",
            "install",
            "nvim-context",
            "nvim-context",
            "--dir",
            only.to_str().unwrap(),
        ],
        temp.path(),
    );
    assert_ok(&output);
    assert!(only.join("nvim-context").join("SKILL.md").is_file());
    assert!(!only.join("nvim-mcp").exists());

    let partial = temp.path().join("partial");
    let output = run(
        &[
            "skills",
            "install",
            "nvim-mcp",
            "generate-safe-nvim-lua",
            "--dir",
            partial.to_str().unwrap(),
        ],
        temp.path(),
    );
    assert_ok(&output);
    assert!(
        partial
            .join("nvim-mcp")
            .join("references")
            .join("connection-safety.md")
            .is_file()
    );
    assert!(
        partial
            .join("generate-safe-nvim-lua")
            .join("lint_rules.py")
            .is_file()
    );
    assert!(!partial.join("nvim-debug").exists());
}

#[test]
fn conflict_blocks_every_write_and_force_preserves_user_files() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("skills");
    assert_ok(&install(&target, &[]));

    let modified = target.join("generate-safe-nvim-lua").join("lint_rules.py");
    fs::write(&modified, "user edit\n").unwrap();
    let extra = target.join("nvim-mcp").join("notes.md");
    fs::write(&extra, "keep me\n").unwrap();
    let deleted = target.join("nvim-context").join("SKILL.md");
    fs::remove_file(&deleted).unwrap();
    let sentinel = temp.path().join("sentinel");
    fs::write(&sentinel, "outside\n").unwrap();

    let blocked = install(&target, &[]);
    assert!(!blocked.status.success());
    let text = stdout(&blocked);
    assert!(text.contains("conflict"), "{text}");
    assert!(text.contains("1 conflict"), "{text}");
    assert_eq!(fs::read_to_string(&modified).unwrap(), "user edit\n");
    assert!(!deleted.exists(), "blocked batch wrote a missing file");
    assert_eq!(fs::read_to_string(&extra).unwrap(), "keep me\n");
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "outside\n");
    assert!(!has_temporary_files(&target));

    let forced = install(&target, &["--force"]);
    assert_ok(&forced);
    assert!(stdout(&forced).contains("replaced"));
    assert_eq!(
        fs::read_to_string(&modified).unwrap(),
        fs::read_to_string(
            source_root()
                .join("generate-safe-nvim-lua")
                .join("lint_rules.py")
        )
        .unwrap()
    );
    assert!(deleted.is_file());
    assert_eq!(fs::read_to_string(&extra).unwrap(), "keep me\n");
    assert!(!has_temporary_files(&target));
}

#[test]
fn reinstall_skips_identical_files_without_touching_them() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("skills");
    assert_ok(&install(&target, &[]));
    let watched = target.join("nvim-debug").join("SKILL.md");
    let before = fs::metadata(&watched).unwrap().modified().unwrap();

    let again = install(&target, &[]);
    assert_ok(&again);
    let text = stdout(&again);
    assert!(text.contains("skipped"), "{text}");
    assert!(text.contains("0 create"), "{text}");
    assert!(text.contains("0 replace"), "{text}");
    let after = fs::metadata(&watched).unwrap().modified().unwrap();
    assert_eq!(before, after, "reinstall rewrote {}", watched.display());
}

#[test]
fn force_preview_lists_replacements_without_writing() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("skills");
    assert_ok(&install(&target, &[]));
    let modified = target.join("nvim-mcp").join("SKILL.md");
    fs::write(&modified, "changed\n").unwrap();
    let before = fs::metadata(&modified).unwrap().modified().unwrap();

    let preview = install(&target, &["--force", "--dry-run"]);
    assert_ok(&preview);
    let text = stdout(&preview);
    assert!(text.contains("replace"), "{text}");
    assert!(text.contains("dry run: no files written"), "{text}");
    assert_eq!(fs::read_to_string(&modified).unwrap(), "changed\n");
    assert_eq!(fs::metadata(&modified).unwrap().modified().unwrap(), before);
}

#[test]
fn directory_that_is_a_file_fails_without_touching_it() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("occupied");
    fs::write(&target, "not a directory\n").unwrap();
    let output = install(&target, &[]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("is not a directory"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), "not a directory\n");
}

#[test]
fn empty_and_path_like_names_fail() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("skills");
    for name in ["../escape", "nested/name", ".", ".."] {
        let output = run(
            &["skills", "install", name, "--dir", target.to_str().unwrap()],
            temp.path(),
        );
        assert!(!output.status.success(), "accepted {name}");
        assert!(!target.exists(), "wrote for {name}");
    }
}

#[cfg(unix)]
#[test]
fn symlinked_template_directory_is_rejected() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::TempDir::new().unwrap();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let target = temp.path().join("skills");
    let skill = target.join("nvim-plugin-dev");
    fs::create_dir_all(&skill).unwrap();
    symlink(&outside, skill.join("templates")).unwrap();

    let output = run(
        &[
            "skills",
            "install",
            "nvim-plugin-dev",
            "--dir",
            target.to_str().unwrap(),
        ],
        temp.path(),
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("symbolic link"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn occupied_reference_directory_blocks_install_without_partial_writes() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("skills");
    let skill = target.join("nvim-plugin-dev");
    fs::create_dir_all(&skill).unwrap();
    let occupied = skill.join("references");
    fs::write(&occupied, "occupied\n").unwrap();

    let output = install(&target, &["nvim-plugin-dev"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("not a directory"),
        "{}",
        stderr(&output)
    );
    assert!(
        !skill.join("SKILL.md").exists(),
        "partial install wrote files"
    );
    assert_eq!(fs::read_to_string(&occupied).unwrap(), "occupied\n");
}

#[test]
fn installed_plugin_dev_references_resolve_without_the_source_tree() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("installed skills");
    assert_ok(&install(&target, &["nvim-plugin-dev"]));
    let skill_dir = target.join("nvim-plugin-dev");
    let text = fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
    let mut rest = text.as_str();
    let mut checked = 0usize;
    while let Some(start) = rest.find("references/") {
        let after = &rest[start..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '`' | ')' | ',' | ';'))
            .unwrap_or(after.len());
        let relative = after[..end].trim_end_matches(['.', ':', '`']);
        if relative.ends_with(".md") {
            assert!(
                skill_dir.join(relative).is_file(),
                "installed skill lacks {relative}"
            );
            checked += 1;
        }
        rest = &after[end.max(1)..];
    }
    assert!(checked >= 3, "SKILL.md did not reference installed files");
}

#[test]
fn installed_templates_can_be_instantiated_without_rewriting_the_original() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("skills");
    assert_ok(&install(&target, &["nvim-plugin-dev"]));
    let installed_templates = target.join("nvim-plugin-dev").join("templates");
    let original_before = fs::read(installed_templates.join("test_plugin.lua")).unwrap();
    let project = temp.path().join("new project");
    fs::create_dir_all(project.join("tests")).unwrap();
    fs::copy(
        installed_templates.join("minimal_init.lua"),
        project.join("tests/minimal_init.lua"),
    )
    .unwrap();
    let template = fs::read_to_string(installed_templates.join("test_plugin.lua")).unwrap();
    let instantiated = template
        .replace(
            "  -- @PROJECT_TEST_BODY@\n  error('replace @PROJECT_TEST_BODY@ before running this template')",
            "  MiniTest.expect.equality(1, 1)",
        );
    assert!(!instantiated.contains("@PROJECT_TEST_BODY@"));
    fs::write(project.join("tests/test_regression.lua"), instantiated).unwrap();
    assert_eq!(
        fs::read(installed_templates.join("test_plugin.lua")).unwrap(),
        original_before,
        "instantiating a template rewrote the installed skill"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_subpath_is_rejected() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::TempDir::new().unwrap();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let target = temp.path().join("skills");
    let skill = target.join("nvim-debug");
    fs::create_dir_all(&skill).unwrap();
    symlink(&outside, skill.join("references")).unwrap();

    let output = run(
        &[
            "skills",
            "install",
            "nvim-debug",
            "--dir",
            target.to_str().unwrap(),
        ],
        temp.path(),
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("symbolic link"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

fn has_temporary_files(root: &Path) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_dir() {
                stack.push(entry.path());
            } else if name.contains(".nvim-mcp-tmp") {
                return true;
            }
        }
    }
    false
}

#[test]
fn installed_lua_skills_run_their_preflight_standalone() {
    for skill in ["generate-safe-nvim-lua", "rewrite-unsafe-nvim-lua"] {
        let temp = tempfile::TempDir::new().unwrap();
        let target = temp.path().join("skills");
        let installed = run(
            &[
                "skills",
                "install",
                skill,
                "--dir",
                target.to_str().unwrap(),
            ],
            temp.path(),
        );
        assert_ok(&installed);
        let skill_dir = target.join(skill);
        assert!(skill_dir.join("SKILL.md").is_file());
        let script = skill_dir.join("lint_rules.py");
        assert!(
            script.is_file(),
            "missing installed script {}",
            script.display()
        );
        // Only the selected skill is installed; the script must not import
        // anything from another skill or from the source tree.
        let others: Vec<_> = fs::read_dir(&target)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != skill)
            .collect();
        assert!(others.is_empty(), "installed extra entries: {others:?}");

        let run_script = |input: &str| -> Output {
            let mut child = Command::new("python3")
                .arg(&script)
                .current_dir(temp.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start python3");
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        };

        let safe = run_script("return vim.api.nvim_buf_get_name(0)");
        assert!(
            safe.status.success(),
            "{skill}: {}",
            String::from_utf8_lossy(&safe.stdout)
        );
        let payload: serde_json::Value =
            serde_json::from_slice(&safe.stdout).expect("safe JSON output");
        assert_eq!(payload["ok"], true, "{skill}: {payload}");

        let blocked = run_script("vim . cmd \"edit other-file.txt\"");
        assert!(!blocked.status.success(), "{skill} accepted a blocked call");
        let payload: serde_json::Value =
            serde_json::from_slice(&blocked.stdout).expect("blocked JSON output");
        assert_eq!(payload["ok"], false, "{skill}: {payload}");
        assert!(
            payload["blocked_patterns"]
                .as_array()
                .is_some_and(|items| !items.is_empty()),
            "{skill}: {payload}"
        );
    }
}

#[test]
fn each_single_skill_install_is_self_contained_outside_the_source_tree() {
    for skill in NEW_SKILLS {
        let temp = tempfile::TempDir::new().unwrap();
        let target = temp.path().join("isolated skills");
        let output = run(
            &[
                "skills",
                "install",
                skill,
                "--dir",
                target.to_str().unwrap(),
            ],
            temp.path(),
        );
        assert_ok(&output);
        let skill_dir = target.join(skill);
        let skill_md = fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert!(
            skill_md.contains("references/connection-safety.md"),
            "{skill}"
        );
        assert!(
            skill_dir
                .join("references")
                .join("connection-safety.md")
                .is_file(),
            "{skill} lacks standalone safety reference"
        );
        if skill == "nvim-debug" {
            assert!(skill_dir.join("references").join("symptoms.md").is_file());
            assert!(
                skill_dir
                    .join("references")
                    .join("plugin-state.md")
                    .is_file(),
                "nvim-debug lacks plugin-state reference"
            );
            assert!(
                skill_dir
                    .join("references")
                    .join("authorized-repair.md")
                    .is_file(),
                "nvim-debug lacks authorized-repair reference"
            );
            assert!(
                skill_dir
                    .join("references")
                    .join("async-execution.md")
                    .is_file(),
                "nvim-debug lacks async-execution reference"
            );
        }
        assert!(
            skill_dir
                .join("references")
                .join("connection-operations.md")
                .is_file(),
            "{skill} lacks connection-operations reference"
        );
        if [
            "nvim-mcp",
            "nvim-debug",
            "nvim-plugin-dev",
            "nvim-performance",
        ]
        .contains(&skill)
        {
            assert!(
                skill_dir
                    .join("references")
                    .join("interaction-state.md")
                    .is_file(),
                "{skill} lacks interaction-state reference"
            );
        } else {
            assert!(
                !skill_dir
                    .join("references")
                    .join("interaction-state.md")
                    .exists(),
                "{skill} should not install interaction-state"
            );
        }
        if ["nvim-mcp", "nvim-debug", "nvim-config-fix"].contains(&skill) {
            assert!(
                skill_dir
                    .join("references")
                    .join("authorized-repair.md")
                    .is_file(),
                "{skill} lacks authorized-repair reference"
            );
        } else {
            assert!(
                !skill_dir
                    .join("references")
                    .join("authorized-repair.md")
                    .exists(),
                "{skill} should not install authorized-repair"
            );
        }
        let has_async = ["nvim-mcp", "nvim-debug"].contains(&skill);
        assert_eq!(
            skill_dir
                .join("references")
                .join("async-execution.md")
                .is_file(),
            has_async,
            "{skill} async-execution installation"
        );
        assert_eq!(
            skill_md.contains("references/async-execution.md"),
            has_async,
            "{skill} async-execution reference"
        );
        if skill == "nvim-config-fix" {
            assert!(!skill_md.contains("references/interaction-state.md"));
            assert!(!skill_md.contains("references/async-execution.md"));
        }
        let has_live_debug = ["nvim-debug", "nvim-plugin-dev"].contains(&skill);
        assert_eq!(
            skill_dir.join("references").join("live-debug.md").is_file(),
            has_live_debug,
            "{skill} live-debug installation"
        );
        assert_eq!(
            skill_md.contains("references/live-debug.md"),
            has_live_debug,
            "{skill} live-debug reference"
        );
        let has_lua_runtime = [
            "nvim-debug",
            "nvim-plugin-dev",
            "nvim-config-fix",
            "nvim-performance",
            "nvim-lsp-debug",
        ]
        .contains(&skill);
        assert_eq!(
            skill_dir
                .join("references")
                .join("lua-runtime-debug.md")
                .is_file(),
            has_lua_runtime,
            "{skill} lua-runtime-debug installation"
        );
        assert_eq!(
            skill_md.contains("references/lua-runtime-debug.md"),
            has_lua_runtime,
            "{skill} lua-runtime-debug reference"
        );
        let ui_automation = skill_dir.join("references").join("ui-automation.md");
        if [
            "nvim-mcp",
            "nvim-debug",
            "nvim-plugin-dev",
            "nvim-theme-dev",
            "nvim-config-fix",
        ]
        .contains(&skill)
        {
            assert!(
                ui_automation.is_file(),
                "{skill} lacks standalone ui-automation reference"
            );
            assert!(
                skill_md.contains("references/ui-automation.md"),
                "{skill} does not reference ui-automation"
            );
        } else {
            assert!(
                !ui_automation.exists(),
                "{skill} should not install ui-automation"
            );
        }
        let entries: Vec<_> = fs::read_dir(&target)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![skill.to_string()]);
    }
}

fn reference_paths_in(text: &str) -> Vec<String> {
    let pattern = regex::Regex::new(r"(?:references/)?[A-Za-z0-9_.-]+\.md").unwrap();
    pattern
        .find_iter(text)
        .map(|found| found.as_str().to_string())
        .filter(|token| token != "SKILL.md")
        .collect()
}

fn missing_references(skill_dir: &Path) -> Vec<String> {
    let mut missing = Vec::new();
    let mut stack = vec![skill_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            for relative in reference_paths_in(&text) {
                // `references/...` is skill-root relative; bare shared names
                // resolve inside the installed `references/` directory.
                let exists = if relative.starts_with("references/") {
                    skill_dir.join(&relative).is_file()
                } else {
                    skill_dir.join("references").join(&relative).is_file()
                        || skill_dir.join(&relative).is_file()
                };
                if !exists {
                    missing.push(format!("{} -> {relative}", path.display()));
                }
            }
        }
    }
    missing.sort();
    missing
}

#[test]
fn every_installed_skill_has_resolvable_markdown_references_and_detects_a_missing_one() {
    for skill in NEW_SKILLS {
        let temp = tempfile::TempDir::new().unwrap();
        let target = temp.path().join("installed refs skills");
        assert_ok(&install(&target, &[skill]));
        let skill_dir = target.join(skill);
        let missing = missing_references(&skill_dir);
        assert!(
            missing.is_empty(),
            "{skill} has missing references: {missing:?}"
        );

        // Negative case: deleting a required resource must be detected.
        let required = if skill == "nvim-debug" {
            "references/plugin-state.md"
        } else {
            "references/connection-safety.md"
        };
        let removed = skill_dir.join(required);
        fs::remove_file(&removed).unwrap();
        let missing = missing_references(&skill_dir);
        assert!(
            missing.iter().any(|entry| entry.contains(required)),
            "{skill} did not detect removed {required}: {missing:?}"
        );
    }
}
