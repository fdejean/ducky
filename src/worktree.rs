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
        Ok(Some(Self {
            repo: PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()),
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
        let output = Command::new("git")
            .args(["diff", "--binary", "--no-ext-diff", "HEAD"])
            .current_dir(worktree)
            .output()
            .await
            .context("reading worktree diff")?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub async fn apply_to_primary(&self, patch: &str) -> Result<()> {
        if patch.trim().is_empty() {
            return Ok(());
        }
        let mut child = Command::new("git")
            .args(["apply", "--3way", "-"])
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
