use std::{
    fs, io,
    path::{Path, PathBuf},
};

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

fn check_skill_dir(path: &Path) -> Result<(), InstallError> {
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

fn check_parents(skill_dir: &Path, relative_path: &str) -> Result<(), InstallError> {
    let Some(parent) = Path::new(relative_path).parent() else {
        return Ok(());
    };
    let mut current = skill_dir.to_path_buf();
    for component in parent.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(InstallError::Symlink { path: current });
            }
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(InstallError::NotADirectory { path: current }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(source) => {
                return Err(InstallError::Io {
                    path: current,
                    source,
                });
            }
        }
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
        Ok(_) => match fs::read(target) {
            Ok(existing) if existing == contents.as_bytes() => Ok(Existing::Same),
            Ok(_) => Ok(Existing::Different),
            Err(source) => Err(InstallError::Io {
                path: target.to_path_buf(),
                source,
            }),
        },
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
        check_skill_dir(&skill_dir)?;
        for file in skill.files {
            check_parents(&skill_dir, file.relative_path)?;
            let target = skill_dir.join(file.relative_path);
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

fn write_atomic(target: &Path, contents: &str) -> io::Result<()> {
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
    let temporary = parent.join(format!(
        ".{}.{}.nvim-mcp-tmp",
        file_name.to_string_lossy(),
        std::process::id()
    ));
    let result = fs::write(&temporary, contents).and_then(|()| fs::rename(&temporary, target));
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

pub fn execute(plan: &InstallPlan, force: bool) -> InstallReport {
    let mut report = InstallReport::default();
    if !force && let Some(conflict) = plan.conflicts.first() {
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
        match write_atomic(&file.target, file.contents) {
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
    let (mut create, mut replace, mut skip) = (0, 0, 0);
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
            Action::Replace => "conflict",
            Action::Skip => {
                skip += 1;
                "skip"
            }
        };
        out.push_str(&format!("{label:<9} {}\n", file.target.display()));
    }
    out.push_str(&format!(
        "summary: {create} create, {replace} replace, {skip} skip, {} conflict\n",
        plan.conflicts.len()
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
            "nvim-lsp-debug",
            "nvim-performance",
            "generate-safe-nvim-lua",
            "rewrite-unsafe-nvim-lua",
        ] {
            assert!(temp.path().join(name).join("SKILL.md").is_file());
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
    }
}
