//! Isolated git worktrees for `ducky run`.
//!
//! A scripted run works in its own branch so its changes can be reviewed before
//! they reach the primary checkout, and discarded without touching it.

use anyhow::{Context, Result, bail};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{io::AsyncWriteExt, process::Command};
use uuid::Uuid;

pub struct WorktreeManager {
    repo: PathBuf,
    /// The commit every worktree created by this manager starts from. Neither
    /// provider commits nor changes to the primary branch may move this base.
    base: String,
}

impl WorktreeManager {
    pub async fn discover(cwd: &Path) -> Result<Option<Self>> {
        let output = Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(cwd)
            .stderr(Stdio::null())
            .output()
            .await?;
        if !output.status.success() {
            return Ok(None);
        }
        let repo = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let base = checked_output(
            Command::new("git")
                .args(["rev-parse", "--verify", "HEAD"])
                .current_dir(&repo),
            "reading the worktree base commit",
        )
        .await?;
        Ok(Some(Self {
            repo,
            base: String::from_utf8_lossy(&base.stdout).trim().to_owned(),
        }))
    }

    pub async fn create(&self, role: &str) -> Result<(PathBuf, String)> {
        let suffix = &Uuid::new_v4().simple().to_string()[..8];
        let branch = format!("ducky/{role}-{suffix}");
        let path = self
            .repo
            .join(".ducky")
            .join("worktrees")
            .join(format!("{role}-{suffix}"));
        let output = Command::new("git")
            .args(["worktree", "add", "-b", &branch])
            .arg(&path)
            .arg(&self.base)
            .current_dir(&self.repo)
            .output()
            .await?;
        if !output.status.success() {
            bail!(
                "git worktree failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok((path, branch))
    }

    pub async fn diff(&self, worktree: &Path) -> Result<String> {
        // A private index snapshots the complete final tree, including new
        // non-ignored files. Using the real index would stage the provider's
        // work; diffing against its HEAD would lose anything it committed.
        let temporary = tempfile::tempdir().context("creating a temporary Git index")?;
        let index = temporary.path().join("index");
        checked_output(
            Command::new("git")
                .args(["read-tree", "HEAD"])
                .current_dir(worktree)
                .env("GIT_INDEX_FILE", &index),
            "initializing the worktree snapshot",
        )
        .await?;
        checked_output(
            Command::new("git")
                .args(["add", "--all", "--", "."])
                .current_dir(worktree)
                .env("GIT_INDEX_FILE", &index),
            "snapshotting worktree files",
        )
        .await?;
        let output = checked_output(
            Command::new("git")
                .args([
                    "diff",
                    "--cached",
                    "--binary",
                    "--no-ext-diff",
                    "--no-textconv",
                    &self.base,
                    "--",
                ])
                .current_dir(worktree)
                .env("GIT_INDEX_FILE", &index),
            "reading worktree diff",
        )
        .await?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub async fn apply_to_primary(&self, patch: &str) -> Result<()> {
        if patch.trim().is_empty() {
            return Ok(());
        }
        let mut child = Command::new("git")
            // Plain apply is atomic on conflict and leaves the user's index
            // alone. --3way can write conflict markers before returning Err.
            .args(["apply", "-"])
            .current_dir(&self.repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("missing git apply stdin")?
            .write_all(patch.as_bytes())
            .await?;
        let output = child.wait_with_output().await?;
        if !output.status.success() {
            bail!(
                "could not integrate worktree: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }
}

async fn checked_output(command: &mut Command, operation: &str) -> Result<std::process::Output> {
    let output = command
        .output()
        .await
        .with_context(|| operation.to_owned())?;
    if !output.status.success() {
        bail!(
            "{operation}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output)
}
