//! Text conflicts may be handed to the collector. Temporary marker commits
//! are removed from its branch before the sandbox starts.
use super::{git, git_cmd, git_out, safe_conflict_path};
use anyhow::Result;
use std::path::Path;

#[derive(Debug)]
struct Problem(String);
impl std::fmt::Display for Problem {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}
impl std::error::Error for Problem {}

pub(crate) fn code(error: &anyhow::Error) -> String {
    error
        .downcast_ref::<Problem>()
        .map(|p| p.0.clone())
        .unwrap_or_else(|| "infrastructure_failed".into())
}

pub(super) fn problem(kind: &str, sha: &str, file: &str) -> anyhow::Error {
    let short = if sha.len() >= 8 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        &sha[..8]
    } else {
        "unknown"
    };
    let path = if file.len() <= 120
        && file.split('/').all(|c| {
            !c.is_empty()
                && !c.starts_with('.')
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        }) {
        file
    } else {
        "unknown"
    };
    Problem(format!("{kind}:{short}:{path}")).into()
}

#[derive(Debug, Default)]
pub(super) struct Conflicts {
    pub files: Vec<(String, String)>,
    pub(super) checkpoint: Option<String>,
    pub collector: bool,
}

impl Conflicts {
    pub fn stage(&mut self, root: &Path, sha: &str) -> Result<()> {
        let out = git_cmd()
            .args(["diff", "--name-only", "--diff-filter=U", "-z"])
            .current_dir(root)
            .output()?;
        let paths =
            std::str::from_utf8(&out.stdout).map_err(|_| problem("merge_conflict", sha, ""))?;
        if !out.status.success() || paths.is_empty() {
            return Err(problem("upstream_apply_failed", sha, ""));
        }
        let files: Vec<_> = paths.split_terminator('\0').collect();
        for file in &files {
            let failure = || problem("merge_conflict", sha, file);
            if !self.collector || file.chars().any(char::is_control) {
                return Err(failure());
            }
            let path = safe_conflict_path(root, file).ok_or_else(failure)?;
            let text = std::fs::read_to_string(path).map_err(|_| failure())?;
            if text.contains('\0')
                || !["<<<<<<< ", "=======", ">>>>>>> "]
                    .iter()
                    .all(|prefix| text.lines().any(|line| line.starts_with(prefix)))
            {
                return Err(failure());
            }
            // Both index sides must be ordinary files. Never silently choose
            // an add/delete, submodule, symlink or binary side.
            let index = git_out(root, &["--literal-pathspecs", "ls-files", "-u", "--", file])?;
            for stage in ["2", "3"] {
                if !index.lines().any(|line| {
                    line.starts_with("100") && line.split_whitespace().nth(2) == Some(stage)
                }) {
                    return Err(failure());
                }
            }
        }
        if self.checkpoint.is_none() {
            self.checkpoint = Some(git_out(root, &["rev-parse", "HEAD"])?);
        }
        for file in files {
            git(root, &["--literal-pathspecs", "add", "--", file])?;
            self.files.push((sha.to_owned(), file.to_owned()));
        }
        Ok(())
    }

    pub fn squash(&self, root: &Path) -> Result<()> {
        if let Some(base) = &self.checkpoint {
            git(root, &["reset", "--soft", base])?;
        }
        Ok(())
    }

    pub fn check(&self, root: &Path, dir: &Path) -> Result<()> {
        for (sha, file) in &self.files {
            let fail = || problem("merge_conflict", sha, file);
            let path = safe_conflict_path(root, file).ok_or_else(fail)?;
            if !path.is_file() {
                return Err(fail());
            }
            let out = git_cmd()
                .arg("--git-dir")
                .arg(dir)
                .arg("--work-tree")
                .arg(root)
                .args(["show", &format!(":{file}")])
                .current_dir(root)
                .output()?;
            let text = std::str::from_utf8(&out.stdout).map_err(|_| fail())?;
            if !out.status.success()
                || text.contains('\0')
                || text.lines().any(|line| {
                    let line = line.trim_start();
                    line.starts_with("<<<<<<<")
                        || line.starts_with(">>>>>>>")
                        || line.starts_with("|||||||")
                        || line.trim_end() == "======="
                })
            {
                return Err(fail());
            }
        }
        Ok(())
    }
}
