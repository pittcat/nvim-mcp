use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;

use super::catalog::{SKILLS, Skill};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Create,
    Replace,
    Skip,
}

#[derive(Debug)]
pub struct PlannedFile {
    pub target: PathBuf,
    pub action: Action,
    contents: &'static str,
}

#[derive(Debug)]
pub struct InstallPlan {
    pub dir: PathBuf,
    pub files: Vec<PlannedFile>,
    pub conflicts: Vec<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("invalid skill name '{name}': use a bare name without path separators")]
    InvalidName { name: String },
    #[error("unknown skill '{name}'")]
    UnknownSkill { name: String },
    #[error("skills directory '{path}' is not a directory")]
    NotADirectory { path: PathBuf },
    #[error("refusing to write '{path}': it is a symbolic link")]
    Symlink { path: PathBuf },
    #[error("refusing to write '{path}': it is not a regular file")]
    NotARegularFile { path: PathBuf },
    #[error("cannot inspect '{path}': {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error(
        "conflicting files under '{dir}': {conflicts:?}; pass --force to replace selected files"
    )]
    Conflicts {
        dir: PathBuf,
        conflicts: Vec<PathBuf>,
    },
}

#[derive(Debug, Default)]
pub struct InstallReport {
    pub created: Vec<PathBuf>,
    pub replaced: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
    pub failure: Option<WriteFailure>,
}

#[derive(Debug)]
pub struct WriteFailure {
    pub path: PathBuf,
    pub message: String,
}

enum Existing {
    Missing,
    Same,
    Different,
}

fn validate_name(name: &str) -> Result<(), InstallError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(InstallError::InvalidName {
            name: name.to_string(),
        });
    }
    Ok(())
}

pub fn select(names: &[String]) -> Result<Vec<&'static Skill>, InstallError> {
    if names.is_empty() {
        return Ok(SKILLS.iter().collect());
    }
    let mut selected: Vec<&'static Skill> = Vec::new();
    for name in names {
        validate_name(name)?;
        let skill = SKILLS
            .iter()
            .find(|skill| skill.name == name)
            .ok_or_else(|| InstallError::UnknownSkill { name: name.clone() })?;
        if !selected.iter().any(|chosen| chosen.name == skill.name) {
            selected.push(skill);
        }
    }
    Ok(selected)
}

fn check_directory(dir: &Path) -> Result<(), InstallError> {
    // The caller-supplied root intentionally follows symlinks: pointing at a
    // linked directory is a valid way to choose a location.
    match fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(InstallError::NotADirectory {
            path: dir.to_path_buf(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(InstallError::Io {
            path: dir.to_path_buf(),
            source,
        }),
    }
}

/// Inspect one child path below the root without following links.
///
/// A missing entry is allowed: the install creates it later. This one helper
/// covers the skill directory and every intermediate directory so both use the
/// same link and type rules.
fn check_subdirectory(path: &Path) -> Result<(), InstallError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(InstallError::Symlink {
            path: path.to_path_buf(),
        }),
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(InstallError::NotADirectory {
            path: path.to_path_buf(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(InstallError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn check_parents(skill_dir: &Path, target: &Path) -> Result<(), InstallError> {
    let Some(parent) = target.strip_prefix(skill_dir).ok().and_then(Path::parent) else {
        return Ok(());
    };
    let mut current = skill_dir.to_path_buf();
    check_subdirectory(&current)?;
    for component in parent.components() {
        current.push(component.as_os_str());
        check_subdirectory(&current)?;
    }
    Ok(())
}

fn inspect_target(target: &Path, contents: &str) -> Result<Existing, InstallError> {
    match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(InstallError::Symlink {
            path: target.to_path_buf(),
        }),
        Ok(metadata) if !metadata.is_file() => Err(InstallError::NotARegularFile {
            path: target.to_path_buf(),
        }),
        Ok(metadata) => {
            let expected = contents.len() as u64;
            // Comparing lengths first keeps a preview of a large or sparse
            // file from reading it into memory.
            if metadata.len() != expected {
                return Ok(Existing::Different);
            }
            let file = fs::File::open(target).map_err(|source| InstallError::Io {
                path: target.to_path_buf(),
                source,
            })?;
            let mut existing = Vec::with_capacity(contents.len() + 1);
            file.take(expected + 1)
                .read_to_end(&mut existing)
                .map_err(|source| InstallError::Io {
                    path: target.to_path_buf(),
                    source,
                })?;
            if existing == contents.as_bytes() {
                Ok(Existing::Same)
            } else {
                Ok(Existing::Different)
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Existing::Missing),
        Err(source) => Err(InstallError::Io {
            path: target.to_path_buf(),
            source,
        }),
    }
}

pub fn plan(names: &[String], dir: &Path) -> Result<InstallPlan, InstallError> {
    let selected = select(names)?;
    check_directory(dir)?;
    let mut files = Vec::new();
    let mut conflicts = Vec::new();
    for skill in selected {
        let skill_dir = dir.join(skill.name);
        check_subdirectory(&skill_dir)?;
        for file in skill.files {
            let target = skill_dir.join(file.relative_path);
            check_parents(&skill_dir, &target)?;
            let action = match inspect_target(&target, file.contents)? {
                Existing::Missing => Action::Create,
                Existing::Same => Action::Skip,
                Existing::Different => {
                    conflicts.push(target.clone());
                    Action::Replace
                }
            };
            files.push(PlannedFile {
                target,
                action,
                contents: file.contents,
            });
        }
    }
    Ok(InstallPlan {
        dir: dir.to_path_buf(),
        files,
        conflicts,
    })
}

impl InstallPlan {
    /// The conflict that blocks the batch, if the caller did not authorize
    /// replacing it. Preview and execute share this rule.
    pub fn blocking_conflict(&self, force: bool) -> Option<&PathBuf> {
        if force { None } else { self.conflicts.first() }
    }
}

fn stage_file(target: &Path, contents: &str) -> io::Result<NamedTempFile> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "target has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    let file_name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target has no file name"))?;
    let mut temporary = tempfile::Builder::new()
        .prefix(&format!(".{}.", file_name.to_string_lossy()))
        .suffix(".nvim-mcp-tmp")
        .tempfile_in(parent)?;
    temporary.write_all(contents.as_bytes())?;
    temporary.flush()?;
    Ok(temporary)
}

/// Write through an exclusively created temporary file in the target's own
/// directory. `Create` must not replace anything that appeared after the plan;
/// only an authorized `Replace` may overwrite.
fn write_atomic(target: &Path, contents: &str, action: Action) -> io::Result<()> {
    let temporary = stage_file(target, contents)?;
    match action {
        Action::Create => temporary
            .persist_noclobber(target)
            .map(|_| ())
            .map_err(|error| error.error),
        Action::Replace => temporary
            .persist(target)
            .map(|_| ())
            .map_err(|error| error.error),
        Action::Skip => unreachable!("skipped files are not written"),
    }
}

pub fn execute(plan: &InstallPlan, force: bool) -> InstallReport {
    let mut report = InstallReport::default();
    if let Some(conflict) = plan.blocking_conflict(force) {
        report.failure = Some(WriteFailure {
            path: conflict.clone(),
            message: "conflicting file not replaced without --force".to_string(),
        });
        return report;
    }
    for file in &plan.files {
        match file.action {
            Action::Skip => {
                report.skipped.push(file.target.clone());
                continue;
            }
            Action::Create | Action::Replace => {}
        }
        // Re-check the path between the plan and the write so a directory or
        // link that appeared after the preview cannot redirect the write.
        if let Err(error) = check_parents(&plan.dir, &file.target) {
            report.failure = Some(WriteFailure {
                path: file.target.clone(),
                message: error.to_string(),
            });
            return report;
        }
        match write_atomic(&file.target, file.contents, file.action) {
            Ok(()) => match file.action {
                Action::Create => report.created.push(file.target.clone()),
                Action::Replace => report.replaced.push(file.target.clone()),
                Action::Skip => {}
            },
            Err(error) => {
                report.failure = Some(WriteFailure {
                    path: file.target.clone(),
                    message: error.to_string(),
                });
                return report;
            }
        }
    }
    report
}

pub fn render_plan(plan: &InstallPlan, force: bool) -> String {
    let mut out = format!("skills directory: {}\n", plan.dir.display());
    let (mut create, mut replace, mut skip, mut conflict) = (0, 0, 0, 0);
    for file in &plan.files {
        let label = match file.action {
            Action::Create => {
                create += 1;
                "create"
            }
            Action::Replace if force => {
                replace += 1;
                "replace"
            }
            Action::Replace => {
                conflict += 1;
                "conflict"
            }
            Action::Skip => {
                skip += 1;
                "skip"
            }
        };
        out.push_str(&format!("{label:<9} {}\n", file.target.display()));
    }
    debug_assert_eq!(
        create + replace + skip + conflict,
        plan.files.len(),
        "every planned file has exactly one final action"
    );
    out.push_str(&format!(
        "summary: {create} create, {replace} replace, {skip} skip, {conflict} conflict\n"
    ));
    out
}

pub fn render_report(report: &InstallReport) -> String {
    let mut out = String::new();
    for path in &report.created {
        out.push_str(&format!("created  {}\n", path.display()));
    }
    for path in &report.replaced {
        out.push_str(&format!("replaced {}\n", path.display()));
    }
    for path in &report.skipped {
        out.push_str(&format!("skipped  {}\n", path.display()));
    }
    if let Some(failure) = &report.failure {
        out.push_str(&format!(
            "failed   {}: {}\n",
            failure.path.display(),
            failure.message
        ));
    }
    out.push_str(&format!(
        "result: {} created, {} replaced, {} skipped{}\n",
        report.created.len(),
        report.replaced.len(),
        report.skipped.len(),
        if report.failure.is_some() {
            ", 1 failed"
        } else {
            ""
        }
    ));
    out
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::{Action, execute, plan, render_plan};

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn install_all(dir: &std::path::Path) -> super::InstallPlan {
        let plan = plan(&[], dir).expect("plan all skills");
        let report = execute(&plan, false);
        assert!(report.failure.is_none(), "{:?}", report.failure);
        plan
    }

    #[test]
    fn installs_all_skills_byte_for_byte() {
        let temp = TempDir::new().unwrap();
        let plan = install_all(temp.path());
        assert_eq!(plan.conflicts.len(), 0);
        assert!(plan.files.len() > 8);
        for file in &plan.files {
            let installed = fs::read(&file.target).unwrap();
            assert_eq!(
                installed,
                file.contents.as_bytes(),
                "{}",
                file.target.display()
            );
            assert_eq!(file.action, Action::Create);
        }
        for name in [
            "nvim-mcp",
            "nvim-context",
            "nvim-debug",
            "nvim-plugin-dev",
            "nvim-config-fix",
            "nvim-lsp-debug",
            "nvim-performance",
            "generate-safe-nvim-lua",
            "rewrite-unsafe-nvim-lua",
        ] {
            assert!(temp.path().join(name).join("SKILL.md").is_file());
        }
    }

    #[test]
    fn role_skills_install_and_upgrade_interaction_reference() {
        let temp = TempDir::new().unwrap();
        for name in [
            "nvim-mcp",
            "nvim-debug",
            "nvim-plugin-dev",
            "nvim-performance",
        ] {
            let mut expected_paths = vec![
                "references/connection-operations.md",
                "references/interaction-state.md",
            ];
            if matches!(name, "nvim-mcp" | "nvim-debug") {
                expected_paths.push("references/authorized-repair.md");
                expected_paths.push("references/async-execution.md");
            }
            if name == "nvim-debug" {
                expected_paths.push("references/plugin-state.md");
            }
            let fresh = plan(&names(&[name]), temp.path()).unwrap();
            let expected_contents: Vec<(String, String)> = expected_paths
                .iter()
                .map(|relative| {
                    let file = fresh
                        .files
                        .iter()
                        .find(|file| file.target.ends_with(relative))
                        .unwrap_or_else(|| panic!("{name} install lacks {relative}"));
                    ((*relative).to_string(), file.contents.to_string())
                })
                .collect();
            let report = execute(&fresh, false);
            assert!(report.failure.is_none(), "{name}: {:?}", report.failure);
            for (relative, contents) in &expected_contents {
                let installed = temp.path().join(name).join(relative);
                assert_eq!(fs::read_to_string(&installed).unwrap(), *contents);
            }
            let skill_md = fs::read_to_string(temp.path().join(name).join("SKILL.md")).unwrap();
            assert!(
                skill_md.contains("references/interaction-state.md"),
                "{name} SKILL.md reference missing"
            );
            assert!(
                skill_md.contains("references/connection-operations.md"),
                "{name} SKILL.md operations reference missing"
            );

            // Simulate an older install: an old interaction reference and
            // missing newly added resources. Forced upgrade updates the
            // existing file and first-writes the new ones.
            let target = temp
                .path()
                .join(name)
                .join("references/interaction-state.md");
            fs::write(&target, "older reference").unwrap();
            for relative in &expected_paths {
                if *relative == "references/interaction-state.md" {
                    continue;
                }
                let path = temp.path().join(name).join(relative);
                if path.is_file() {
                    fs::remove_file(&path).unwrap();
                }
            }
            let upgrade = plan(&names(&[name]), temp.path()).unwrap();
            assert_eq!(upgrade.conflicts, vec![target.clone()]);
            assert!(execute(&upgrade, false).failure.is_some());
            let forced = execute(&upgrade, true);
            assert!(forced.failure.is_none(), "{name}: {:?}", forced.failure);
            for (relative, contents) in &expected_contents {
                let installed = temp.path().join(name).join(relative);
                assert_eq!(fs::read_to_string(&installed).unwrap(), *contents);
                if relative == "references/interaction-state.md" {
                    assert!(forced.replaced.contains(&installed));
                } else {
                    assert!(
                        forced.created.contains(&installed),
                        "{name} upgrade did not first-write {relative}"
                    );
                }
            }
        }
    }

    #[test]
    fn debugging_guidance_ships_and_force_upgrade_replaces_old_copy() {
        let temp = TempDir::new().unwrap();

        // Fresh install of every skill ships the shared discovery and
        // repeated-debugging guidance plus each affected skill entry.
        let all = plan(&[], temp.path()).unwrap();
        let report = execute(&all, false);
        assert!(report.failure.is_none(), "{:?}", report.failure);
        let shared = fs::read_to_string(
            temp.path()
                .join("nvim-plugin-dev")
                .join("references/connection-safety.md"),
        )
        .unwrap();
        for needle in [
            "socket path",
            "resolve_instance",
            "targets",
            "Repeated debugging",
            "Source visibility",
            "vim.schedule",
            "on_lines",
            "TextChanged",
        ] {
            assert!(shared.contains(needle), "shared safety lacks {needle}");
        }
        let plugin_dev =
            fs::read_to_string(temp.path().join("nvim-plugin-dev").join("SKILL.md")).unwrap();
        for needle in [
            "Source, loaded module and residual side effects",
            "package.loaded",
            "clean restart",
            "Observe an expected change within a deadline",
            "TextChanged",
            "on_lines",
            "vim.schedule",
        ] {
            assert!(plugin_dev.contains(needle), "plugin-dev lacks {needle}");
        }
        let debug_skill =
            fs::read_to_string(temp.path().join("nvim-debug").join("SKILL.md")).unwrap();
        for needle in [
            "Lua module load failures",
            "lua_module_load_failed",
            "execution_status",
        ] {
            assert!(debug_skill.contains(needle), "nvim-debug lacks {needle}");
        }
        let plugin_state = fs::read_to_string(
            temp.path()
                .join("nvim-debug")
                .join("references/plugin-state.md"),
        )
        .unwrap();
        assert!(plugin_state.contains("Source, module and side effects"));
        let nvim_mcp = fs::read_to_string(temp.path().join("nvim-mcp").join("SKILL.md")).unwrap();
        assert!(nvim_mcp.contains("targets"));
        assert!(nvim_mcp.contains("resolve_instance"));

        // Simulate an older install: conflicting files block the upgrade
        // without force, and force replaces only the conflicting copies.
        let old_files = [
            ("nvim-plugin-dev", "SKILL.md"),
            ("nvim-debug", "SKILL.md"),
            ("nvim-debug", "references/plugin-state.md"),
            ("nvim-mcp", "references/connection-safety.md"),
        ];
        for (skill, relative) in old_files {
            fs::write(temp.path().join(skill).join(relative), "older copy\n").unwrap();
        }
        let upgrade = plan(&[], temp.path()).unwrap();
        assert_eq!(upgrade.conflicts.len(), old_files.len());
        let blocked = execute(&upgrade, false);
        assert!(blocked.failure.is_some(), "conflicts must block batch");
        for (skill, relative) in old_files {
            assert_eq!(
                fs::read_to_string(temp.path().join(skill).join(relative)).unwrap(),
                "older copy\n",
                "{skill}/{relative} must stay untouched without force"
            );
        }
        let forced = execute(&upgrade, true);
        assert!(forced.failure.is_none(), "{:?}", forced.failure);
        let replaced_plugin_dev =
            fs::read_to_string(temp.path().join("nvim-plugin-dev").join("SKILL.md")).unwrap();
        assert!(replaced_plugin_dev.contains("Source, loaded module and residual side effects"));
        let replaced_safety = fs::read_to_string(
            temp.path()
                .join("nvim-mcp")
                .join("references/connection-safety.md"),
        )
        .unwrap();
        assert!(replaced_safety.contains("Repeated debugging"));
    }

    #[test]
    fn repair_async_and_plugin_state_install_matrix() {
        let temp = TempDir::new().unwrap();
        for name in [
            "nvim-mcp",
            "nvim-context",
            "nvim-debug",
            "nvim-plugin-dev",
            "nvim-config-fix",
            "nvim-lsp-debug",
            "nvim-performance",
            "generate-safe-nvim-lua",
            "rewrite-unsafe-nvim-lua",
        ] {
            let plan = plan(&names(&[name]), temp.path()).unwrap();
            let has = |relative: &str| {
                plan.files
                    .iter()
                    .any(|file| file.target.ends_with(relative))
            };
            assert!(has("references/connection-operations.md"), "{name}");
            assert_eq!(
                has("references/authorized-repair.md"),
                matches!(name, "nvim-mcp" | "nvim-debug" | "nvim-config-fix"),
                "{name} authorized-repair"
            );
            assert_eq!(
                has("references/async-execution.md"),
                matches!(name, "nvim-mcp" | "nvim-debug"),
                "{name} async-execution"
            );
            assert_eq!(
                has("references/interaction-state.md"),
                matches!(
                    name,
                    "nvim-mcp" | "nvim-debug" | "nvim-plugin-dev" | "nvim-performance"
                ),
                "{name} interaction-state"
            );
            assert_eq!(
                has("references/plugin-state.md"),
                name == "nvim-debug",
                "{name} plugin-state"
            );
            let skill_md = plan
                .files
                .iter()
                .find(|file| file.target.ends_with("SKILL.md"))
                .unwrap()
                .contents;
            assert_eq!(
                skill_md.contains("references/async-execution.md"),
                matches!(name, "nvim-mcp" | "nvim-debug"),
                "{name} async reference"
            );
            assert_eq!(
                skill_md.contains("references/authorized-repair.md"),
                matches!(name, "nvim-mcp" | "nvim-debug" | "nvim-config-fix"),
                "{name} repair reference"
            );
            if name == "nvim-config-fix" {
                assert!(!skill_md.contains("references/interaction-state.md"));
                assert!(!skill_md.contains("references/async-execution.md"));
            }
        }
    }

    #[test]
    fn single_and_multiple_selection() {
        let temp = TempDir::new().unwrap();
        let plan = plan(
            &names(&["nvim-debug", "nvim-debug", "nvim-context"]),
            temp.path(),
        )
        .unwrap();
        let skills: std::collections::HashSet<_> = plan
            .files
            .iter()
            .filter_map(|file| {
                file.target
                    .strip_prefix(&plan.dir)
                    .ok()?
                    .components()
                    .next()
                    .map(|component| component.as_os_str().to_owned())
            })
            .collect();
        assert_eq!(skills.len(), 2);
        assert!(skills.contains(std::ffi::OsStr::new("nvim-debug")));
        assert!(skills.contains(std::ffi::OsStr::new("nvim-context")));
        assert!(execute(&plan, false).failure.is_none());
        assert!(!temp.path().join("nvim-mcp").exists());
    }

    #[test]
    fn conflict_blocks_the_whole_batch() {
        let temp = TempDir::new().unwrap();
        install_all(temp.path());
        let modified = temp
            .path()
            .join("generate-safe-nvim-lua")
            .join("lint_rules.py");
        fs::write(&modified, "user edit").unwrap();
        fs::remove_file(temp.path().join("nvim-context").join("SKILL.md")).unwrap();

        let plan = plan(&[], temp.path()).unwrap();
        assert_eq!(plan.conflicts, vec![modified.clone()]);
        let report = execute(&plan, false);
        assert!(report.failure.is_some());
        assert!(report.created.is_empty());
        assert!(!temp.path().join("nvim-context").join("SKILL.md").exists());
        assert_eq!(fs::read_to_string(&modified).unwrap(), "user edit");

        let forced = execute(&plan, true);
        assert!(forced.failure.is_none());
        assert!(!fs::read_to_string(&modified).unwrap().is_empty());
        assert!(temp.path().join("nvim-context").join("SKILL.md").is_file());
    }

    #[test]
    fn reinstall_skips_identical_files_and_preserves_extras() {
        let temp = TempDir::new().unwrap();
        let first = install_all(temp.path());
        let extra = temp.path().join("nvim-mcp").join("notes.md");
        fs::write(&extra, "keep me").unwrap();

        let second = plan(&[], temp.path()).unwrap();
        assert!(second.conflicts.is_empty());
        assert!(second.files.iter().all(|file| file.action == Action::Skip));
        let report = execute(&second, false);
        assert_eq!(report.skipped.len(), first.files.len());
        assert!(report.created.is_empty());
        assert!(report.replaced.is_empty());
        assert_eq!(fs::read_to_string(&extra).unwrap(), "keep me");
    }

    #[test]
    fn preview_reports_conflicts_without_writing() {
        let temp = TempDir::new().unwrap();
        install_all(temp.path());
        let modified = temp.path().join("nvim-mcp").join("SKILL.md");
        fs::write(&modified, "changed").unwrap();
        let plan = plan(&[], temp.path()).unwrap();
        let preview = render_plan(&plan, false);
        assert!(preview.contains("conflict"));
        assert!(preview.contains("1 conflict"));
        assert_eq!(fs::read_to_string(&modified).unwrap(), "changed");
        let forced_preview = render_plan(&plan, true);
        assert!(forced_preview.contains("replace"));
        assert!(forced_preview.contains("1 replace"));
    }

    #[test]
    fn rejects_bad_names_and_directories() {
        let temp = TempDir::new().unwrap();
        assert!(plan(&names(&["../escape"]), temp.path()).is_err());
        assert!(plan(&names(&[""]), temp.path()).is_err());
        assert!(plan(&names(&["."]), temp.path()).is_err());
        assert!(plan(&names(&["not-a-skill"]), temp.path()).is_err());

        let file_target = temp.path().join("file");
        fs::write(&file_target, "x").unwrap();
        assert!(plan(&[], &file_target).is_err());

        let nested = temp.path().join("nested");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("nvim-mcp"), "x").unwrap();
        assert!(plan(&names(&["nvim-mcp"]), &nested).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_subpaths() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let skills = temp.path().join("skills");
        fs::create_dir(&skills).unwrap();
        let skill = skills.join("nvim-mcp");
        fs::create_dir(&skill).unwrap();
        symlink(&outside, skill.join("references")).unwrap();

        let error = plan(&names(&["nvim-mcp"]), &skills).unwrap_err();
        assert!(matches!(error, super::InstallError::Symlink { .. }));

        let linked_skill = skills.join("nvim-context");
        symlink(&outside, &linked_skill).unwrap();
        let error = plan(&names(&["nvim-context"]), &skills).unwrap_err();
        assert!(matches!(error, super::InstallError::Symlink { .. }));
    }

    #[test]
    fn failure_keeps_completed_files_and_cleans_temporary_files() {
        let temp = TempDir::new().unwrap();
        let plan = plan(&names(&["nvim-mcp"]), temp.path()).unwrap();
        let skill_dir = temp.path().join("nvim-mcp");
        fs::create_dir(&skill_dir).unwrap();
        fs::write(skill_dir.join("references"), "not a directory").unwrap();

        let report = execute(&plan, false);
        let failure = report.failure.expect("write must fail");
        assert_eq!(
            failure.path,
            skill_dir.join("references").join("connection-safety.md")
        );
        assert_eq!(report.created, vec![skill_dir.join("SKILL.md")]);
        assert!(fs::read_to_string(skill_dir.join("SKILL.md")).is_ok());

        let leftovers: Vec<_> = fs::read_dir(&skill_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains(".nvim-mcp-tmp")
            })
            .collect();
        assert!(leftovers.is_empty(), "temporary files left behind");

        fs::remove_file(skill_dir.join("references")).unwrap();
        let retry_plan = super::plan(&names(&["nvim-mcp"]), temp.path()).unwrap();
        let retry = execute(&retry_plan, false);
        assert!(retry.failure.is_none(), "{:?}", retry.failure);
        assert!(
            skill_dir
                .join("references")
                .join("connection-safety.md")
                .is_file()
        );
        assert_eq!(retry.skipped, vec![skill_dir.join("SKILL.md")]);
    }

    #[test]
    fn create_never_overwrites_a_target_that_appeared_after_plan() {
        let temp = TempDir::new().unwrap();
        let plan = plan(&names(&["nvim-mcp"]), temp.path()).unwrap();
        let skill_dir = temp.path().join("nvim-mcp");
        fs::create_dir(&skill_dir).unwrap();
        let target = skill_dir.join("SKILL.md");
        fs::write(&target, "intruder\n").unwrap();

        let report = execute(&plan, false);
        assert!(report.failure.is_some());
        assert!(report.created.is_empty());
        assert_eq!(fs::read_to_string(&target).unwrap(), "intruder\n");
    }

    #[cfg(unix)]
    #[test]
    fn create_refuses_a_link_that_appeared_after_plan() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let plan = plan(&names(&["nvim-mcp"]), temp.path()).unwrap();
        let skill_dir = temp.path().join("nvim-mcp");
        fs::create_dir(&skill_dir).unwrap();
        let outside = temp.path().join("sentinel");
        fs::write(&outside, "outside\n").unwrap();
        let target = skill_dir.join("SKILL.md");
        symlink(&outside, &target).unwrap();

        let report = execute(&plan, false);
        assert!(report.failure.is_some());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "outside\n");
        assert!(
            fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn authorized_replace_swaps_the_link_entry_without_following_it() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let skill_dir = temp.path().join("nvim-mcp");
        fs::create_dir_all(&skill_dir).unwrap();
        let target = skill_dir.join("SKILL.md");
        fs::write(&target, "user edit\n").unwrap();
        let plan = plan(&names(&["nvim-mcp"]), temp.path()).unwrap();
        assert_eq!(plan.conflicts, vec![target.clone()]);

        let outside = temp.path().join("sentinel");
        fs::write(&outside, "outside\n").unwrap();
        fs::remove_file(&target).unwrap();
        symlink(&outside, &target).unwrap();

        let report = execute(&plan, true);
        assert!(report.failure.is_none(), "{:?}", report.failure);
        assert_eq!(report.replaced, vec![target.clone()]);
        assert_eq!(fs::read_to_string(&outside).unwrap(), "outside\n");
        assert!(
            !fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let expected = plan
            .files
            .iter()
            .find(|file| file.target == target)
            .unwrap()
            .contents;
        assert_eq!(fs::read_to_string(&target).unwrap(), expected);
    }

    #[test]
    fn preview_counts_are_mutually_exclusive() {
        let temp = TempDir::new().unwrap();
        install_all(temp.path());
        fs::write(temp.path().join("nvim-mcp").join("SKILL.md"), "a").unwrap();
        fs::write(
            temp.path()
                .join("nvim-debug")
                .join("references")
                .join("symptoms.md"),
            "b",
        )
        .unwrap();
        fs::remove_file(temp.path().join("nvim-context").join("SKILL.md")).unwrap();

        let second = plan(&[], temp.path()).unwrap();
        let text = render_plan(&second, false);
        let create = second
            .files
            .iter()
            .filter(|file| file.action == Action::Create)
            .count();
        let replace = second
            .files
            .iter()
            .filter(|file| file.action == Action::Replace)
            .count();
        let skip = second
            .files
            .iter()
            .filter(|file| file.action == Action::Skip)
            .count();
        assert_eq!(create, 1, "{text}");
        assert_eq!(replace, 2, "{text}");
        assert_eq!(create + replace + skip, second.files.len(), "{text}");
        assert!(text.contains("1 create"), "{text}");
        assert!(text.contains("0 replace"), "{text}");
        assert!(text.contains("2 conflict"), "{text}");
        assert!(text.contains("summary:"), "{text}");
        assert!(second.blocking_conflict(false).is_some());
        assert!(second.blocking_conflict(true).is_none());

        let forced = render_plan(&second, true);
        assert!(forced.contains("2 replace"), "{forced}");
        assert!(forced.contains("0 conflict"), "{forced}");
    }

    #[test]
    fn preview_skips_reading_a_large_existing_file() {
        let temp = TempDir::new().unwrap();
        let skill_dir = temp.path().join("nvim-mcp");
        fs::create_dir(&skill_dir).unwrap();
        let target = skill_dir.join("SKILL.md");
        let file = fs::File::create(&target).unwrap();
        file.set_len(64 * 1024 * 1024).unwrap();

        let plan = plan(&names(&["nvim-mcp"]), temp.path()).unwrap();
        assert_eq!(plan.conflicts, vec![target]);
    }
}
