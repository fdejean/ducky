//! Isolated git worktrees for interactive sessions and `ducky run`.
//!
//! A scripted run works in its own branch so its changes can be reviewed before
//! they reach the primary checkout, and discarded without touching it.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{io::AsyncWriteExt, process::Command};
use uuid::Uuid;

fn git() -> Command {
    let command = Command::new("git");
    #[cfg(test)]
    let command = {
        let mut command = command;
        command
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE");
        command
    };
    command
}

pub struct WorktreeManager {
    repo: PathBuf,
    /// Every snapshot and child worktree uses the original commit.
    base: String,
}

/// A session's durable directory choices, including its repository branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorktree {
    pub original_directory: PathBuf,
    /// The working directory, preserving a repository-relative subdirectory.
    pub path: PathBuf,
    pub branch: String,
}

/// Creates a persistent session worktree without changing the original files.
/// A missing git executable or non-repository directory has no worktree.
pub async fn prepare_session(cwd: &Path, id: &str) -> Result<Option<SessionWorktree>> {
    anyhow::ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "invalid session ID for worktree"
    );
    let Some(manager) = WorktreeManager::discover(cwd).await? else {
        return Ok(None);
    };
    let original_directory = cwd.canonicalize().context("opening session directory")?;
    let repo = manager.repo.canonicalize().context("opening repository")?;
    let relative = original_directory
        .strip_prefix(&repo)
        .context("session directory is outside the repository")?;
    let output = git()
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(&repo)
        .output()
        .await
        .context("locating git metadata")?;
    anyhow::ensure!(
        output.status.success(),
        "could not locate git metadata: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let common = PathBuf::from(
        String::from_utf8(output.stdout)
            .context("git metadata path is not UTF-8")?
            .trim(),
    );
    // The ledger owns the full ID; Git only needs a short, stable local name.
    // Hash the entire ID so sessions sharing a prefix still get distinct names.
    let slug = session_slug(id);
    let root = common.join("ducky-worktrees").join(&slug);
    let branch = format!("ducky/{slug}");
    let output = git()
        .args(["worktree", "add", "-b", &branch])
        .arg(&root)
        .arg("HEAD")
        .current_dir(&repo)
        .output()
        .await
        .context("creating session worktree")?;
    anyhow::ensure!(
        output.status.success(),
        "could not create session worktree: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let mut path = root;
    // A dirty original can replace a committed symlink with a directory. Do
    // not follow that old symlink out of the freshly checked-out worktree.
    for component in relative.components() {
        path.push(component);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) => anyhow::ensure!(
                metadata.is_dir() && !metadata.file_type().is_symlink(),
                "worktree project path is not a regular directory: {}",
                path.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Empty/untracked project subdirectories need not exist in HEAD.
                std::fs::create_dir(&path).context("opening worktree project directory")?;
            }
            Err(error) => return Err(error).context("checking worktree project directory"),
        }
    }
    Ok(Some(SessionWorktree {
        original_directory,
        path,
        branch,
    }))
}

fn session_slug(id: &str) -> String {
    let digest = Sha256::digest(id.as_bytes());
    digest[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl WorktreeManager {
    pub async fn discover(cwd: &Path) -> Result<Option<Self>> {
        let output = match git()
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(cwd)
            .stderr(Stdio::null())
            .output()
            .await
        {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !output.status.success() {
            return Ok(None);
        }
        let repo = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let base = checked_output(
            git()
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
        let output = git()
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
            git()
                .args(["read-tree", "HEAD"])
                .current_dir(worktree)
                .env("GIT_INDEX_FILE", &index),
            "initializing the worktree snapshot",
        )
        .await?;
        checked_output(
            git()
                .args(["add", "--all", "--", "."])
                .current_dir(worktree)
                .env("GIT_INDEX_FILE", &index),
            "snapshotting worktree files",
        )
        .await?;
        let output = checked_output(
            git()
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
        let mut child = git()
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

#[cfg(test)]
mod tests {
    use super::*;

    async fn command(cwd: &Path, args: &[&str]) {
        let output = git().args(args).current_dir(cwd).output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    async fn repository() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let template = temp.path().join("empty-template");
        std::fs::create_dir(&template).unwrap();
        command(
            temp.path(),
            &["init", "-q", "--template", template.to_str().unwrap()],
        )
        .await;
        command(temp.path(), &["config", "user.name", "Ducky Test"]).await;
        command(temp.path(), &["config", "user.email", "ducky@example.test"]).await;
        temp
    }

    #[tokio::test]
    async fn session_worktree_preserves_subdirectory_and_original_changes() {
        let temp = repository().await;
        let project = temp.path().join("nested/project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("answer.txt"), "committed").unwrap();
        command(temp.path(), &["add", "."]).await;
        command(temp.path(), &["commit", "-qm", "initial"]).await;
        std::fs::write(project.join("answer.txt"), "original draft").unwrap();
        let worktree = prepare_session(&project, "session-one")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(worktree.original_directory, project);
        assert!(
            worktree
                .path
                .ends_with(format!("{}/nested/project", session_slug("session-one")))
        );
        assert_eq!(
            std::fs::read_to_string(worktree.path.join("answer.txt")).unwrap(),
            "committed"
        );
        std::fs::write(worktree.path.join("answer.txt"), "isolated work").unwrap();
        assert_eq!(
            std::fs::read_to_string(project.join("answer.txt")).unwrap(),
            "original draft"
        );
        assert!(
            prepare_session(&project, "session-one").await.is_err(),
            "existing work must not be overwritten"
        );
        assert_eq!(
            std::fs::read_to_string(worktree.path.join("answer.txt")).unwrap(),
            "isolated work"
        );
        // Starting another session from a worktree uses the common git store.
        let next = prepare_session(&worktree.path, "session-two")
            .await
            .unwrap()
            .unwrap();
        assert!(
            next.path
                .ends_with(format!("{}/nested/project", session_slug("session-two")))
        );
    }

    #[tokio::test]
    async fn session_names_are_short_and_distinguish_ids_with_the_same_prefix() {
        let temp = repository().await;
        std::fs::write(temp.path().join("file"), "committed").unwrap();
        command(temp.path(), &["add", "."]).await;
        command(temp.path(), &["commit", "-qm", "initial"]).await;
        let id = "4905b8ac-3d1b-45ff-ba82-ff9af16365e7";
        let first = prepare_session(temp.path(), id).await.unwrap().unwrap();
        let second = prepare_session(temp.path(), "4905b8ac-3d1b-45ff-ba82-ff9af16365e8")
            .await
            .unwrap()
            .unwrap();
        let name = first.path.file_name().unwrap().to_str().unwrap();
        assert_eq!(name.len(), 12);
        assert_eq!(first.branch, format!("ducky/{name}"));
        assert_ne!(first.path, second.path);
        assert!(prepare_session(temp.path(), id).await.is_err());
        assert_eq!(
            std::fs::read_to_string(first.path.join("file")).unwrap(),
            "committed"
        );
    }

    #[tokio::test]
    async fn non_git_is_explicitly_absent_and_an_unborn_repository_reports_failure() {
        let temp = tempfile::tempdir().unwrap();
        assert!(
            prepare_session(temp.path(), "plain")
                .await
                .unwrap()
                .is_none()
        );
        assert!(prepare_session(temp.path(), "../escape").await.is_err());
        let repo = repository().await;
        assert!(prepare_session(repo.path(), "unborn").await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_committed_symlink_cannot_redirect_the_worktree_project() {
        let temp = repository().await;
        let outside = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::os::unix::fs::symlink(outside.path(), &project).unwrap();
        command(temp.path(), &["add", "project"]).await;
        command(temp.path(), &["commit", "-qm", "initial"]).await;
        std::fs::remove_file(&project).unwrap();
        std::fs::create_dir(&project).unwrap();
        let error = prepare_session(&project, "symlink-project")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not a regular directory"));
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }
}
