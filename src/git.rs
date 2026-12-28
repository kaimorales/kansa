use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tracing::warn;

#[derive(Debug)]
pub struct RevisionChanged;
impl std::fmt::Display for RevisionChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "PR head or base moved during review. Retry on the current revision."
        )
    }
}
impl std::error::Error for RevisionChanged {}

pub struct GitWorkspace {
    git_bin: String,
    gh_bin: String,
    mirrors_dir: PathBuf,
    worktrees_dir: PathBuf,
}

pub struct WorktreeGuard {
    git_bin: String,
    mirror_path: PathBuf,
    worktree_path: PathBuf,
}

impl WorktreeGuard {
    pub fn path(&self) -> &Path {
        &self.worktree_path
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        let _ = Command::new(&self.git_bin)
            .args([
                "--git-dir",
                &self.mirror_path.to_string_lossy(),
                "worktree",
                "remove",
                "--force",
                &self.worktree_path.to_string_lossy(),
            ])
            .output();
        if self.worktree_path.exists() {
            if let Err(e) = fs::remove_dir_all(&self.worktree_path) {
                warn!(
                    path = %self.worktree_path.display(),
                    error = %e,
                    "failed to remove ephemeral worktree directory"
                );
            }
        }
    }
}

impl GitWorkspace {
    pub fn new(git_bin: String, gh_bin: String, data_dir: &Path) -> Result<Self> {
        let mirrors_dir = data_dir.join("mirrors");
        let worktrees_dir = data_dir.join("worktrees");
        fs::create_dir_all(&mirrors_dir)?;
        fs::create_dir_all(&worktrees_dir)?;
        Ok(Self {
            git_bin,
            gh_bin,
            mirrors_dir,
            worktrees_dir,
        })
    }

    pub fn checkout_pr(
        &self,
        repo: &str,
        pr_number: u64,
        base_branch: &str,
        head_sha: &str,
    ) -> Result<WorktreeGuard> {
        let slug = sanitize_slug(repo);
        let mirror_path = self.mirrors_dir.join(format!("{slug}.git"));

        if !mirror_path.exists() {
            let out = Command::new(&self.gh_bin)
                .args([
                    "repo",
                    "clone",
                    repo,
                    &mirror_path.to_string_lossy(),
                    "--",
                    "--bare",
                ])
                .output()
                .with_context(|| format!("failed to run `{} repo clone {}`", self.gh_bin, repo))?;
            if !out.status.success() {
                bail!(
                    "gh repo clone --bare {} failed: {}",
                    repo,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
        }

        // Fetch PR head ref and base branch into the bare mirror.
        let pr_ref = format!("+refs/pull/{pr_number}/head:refs/verdict/pr-{pr_number}");
        let base_ref = format!("+refs/heads/{base_branch}:refs/remotes/origin/{base_branch}");
        let fetch = Command::new(&self.git_bin)
            .args([
                "--git-dir",
                &mirror_path.to_string_lossy(),
                "fetch",
                "--no-tags",
                "--prune",
                "origin",
                &pr_ref,
                &base_ref,
            ])
            .output()
            .context("failed to run git fetch")?;
        if !fetch.status.success() {
            bail!(
                "git fetch {} PR #{} failed: {}",
                repo,
                pr_number,
                String::from_utf8_lossy(&fetch.stderr).trim()
            );
        }

        // Prune any stale worktree metadata before creating a fresh detached worktree.
        let _ = Command::new(&self.git_bin)
            .args([
                "--git-dir",
                &mirror_path.to_string_lossy(),
                "worktree",
                "prune",
            ])
            .output();

        anyhow::ensure!(
            head_sha.len() == 40 && head_sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid PR commit ID"
        );
        let target_ref = format!("refs/verdict/pr-{pr_number}");
        let fetched = Command::new(&self.git_bin)
            .arg("--git-dir")
            .arg(&mirror_path)
            .args(["rev-parse", "--verify", &target_ref])
            .output()?;
        anyhow::ensure!(
            fetched.status.success() && String::from_utf8_lossy(&fetched.stdout).trim() == head_sha,
            RevisionChanged
        );
        let short_sha = &head_sha[..8];
        let wt_path = self.worktrees_dir.join(format!(
            "{slug}__pr{pr_number}__{short_sha}__{}",
            std::process::id()
        ));
        if wt_path.exists() {
            let _ = fs::remove_dir_all(&wt_path);
        }

        let add = Command::new(&self.git_bin)
            .args([
                "--git-dir",
                &mirror_path.to_string_lossy(),
                "worktree",
                "add",
                "--detach",
                "--force",
                &wt_path.to_string_lossy(),
                head_sha,
            ])
            .output()
            .context("failed to run git worktree add")?;
        if !add.status.success() {
            bail!(
                "git worktree add failed for {}#{}: {}",
                repo,
                pr_number,
                String::from_utf8_lossy(&add.stderr).trim()
            );
        }

        Ok(WorktreeGuard {
            git_bin: self.git_bin.clone(),
            mirror_path,
            worktree_path: wt_path,
        })
    }
}

fn sanitize_slug(repo: &str) -> String {
    repo.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
