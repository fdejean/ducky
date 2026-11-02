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

/// Where a new session worktree starts.
///
/// [`DefaultBranch`](Self::DefaultBranch) is the repository's default branch.
/// [`CurrentBranch`](Self::CurrentBranch) is the branch checked out where Ducky
/// was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorktreeBase {
    #[default]
    #[serde(rename = "default", alias = "default-branch")]
    DefaultBranch,
    #[serde(rename = "current", alias = "current-branch")]
    CurrentBranch,
}

impl WorktreeBase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DefaultBranch => "default",
            Self::CurrentBranch => "current",
        }
    }

    /// The words the config panel uses.
    pub fn label(self) -> &'static str {
        match self {
            Self::DefaultBranch => "default branch",
            Self::CurrentBranch => "current branch",
        }
    }
}

impl std::fmt::Display for WorktreeBase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A session's durable directory choices, including its repository branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorktree {
    pub original_directory: PathBuf,
    /// The working directory, preserving a repository-relative subdirectory.
    pub path: PathBuf,
    pub branch: String,
    /// Where this worktree started, in the words shown when it was created.
    /// Empty for a session saved before the base was recorded.
    #[serde(default)]
    pub base: String,
}

/// Creates a persistent session worktree without changing the original files.
/// A missing git executable or non-repository directory has no worktree.
pub async fn prepare_session(
    cwd: &Path,
    id: &str,
    base: WorktreeBase,
) -> Result<Option<SessionWorktree>> {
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
    let start = worktree_start(&repo, base).await?;
    let output = git()
        .args(["worktree", "add", "-b", &branch])
        .arg(&root)
        .arg(&start.revision)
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
        base: start.described,
    }))
}

/// Removes a session worktree Ducky made and nobody used, and its branch.
///
/// Only a checkout exactly as [`prepare_session`] left it goes: nothing changed
/// in the tree, nothing untracked, no commit that exists nowhere else. Anything
/// more is somebody's work — a Ducky left idle while its user edited there by
/// hand — and work is kept however the session ended. Returns whether the
/// worktree was removed; `false` is "kept", and is not an error.
///
/// This is the one operation in the crate that deletes a checkout, and the path
/// comes from a saved conversation, so it is checked before it is believed: the
/// branch must be Ducky's, the path must lie under `ducky-worktrees`, and git
/// itself must list it as a *linked* worktree of the original directory's
/// repository — never the main one. A path that fails any of these is left
/// alone, and the caller is told why.
pub async fn discard_session(tree: &SessionWorktree) -> Result<bool> {
    anyhow::ensure!(
        tree.branch.starts_with("ducky/"),
        "refusing to remove {}: {} is not a Ducky session branch",
        tree.path.display(),
        tree.branch
    );
    anyhow::ensure!(
        tree.path
            .components()
            .any(|component| component.as_os_str() == "ducky-worktrees"),
        "refusing to remove {}: it is not a Ducky session worktree",
        tree.path.display()
    );
    if !tree.path.is_dir() {
        return Ok(false); // already gone; nothing to discard
    }
    // The session may have started in a subdirectory, in which case `path` is
    // inside the worktree rather than its root. Git names the root.
    let Some(root) = git_text(&tree.path, &["rev-parse", "--show-toplevel"]).await? else {
        return Ok(false);
    };
    let root = PathBuf::from(root)
        .canonicalize()
        .context("resolving the session worktree")?;
    let listed = git_text(
        &tree.original_directory,
        &["worktree", "list", "--porcelain"],
    )
    .await?
    .unwrap_or_default();
    // The first block is the main worktree, which this must never touch.
    let linked = listed.split("\n\n").skip(1).any(|entry| {
        entry
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("worktree "))
            .and_then(|path| Path::new(path).canonicalize().ok())
            .is_some_and(|path| path == root)
    });
    if !linked {
        return Ok(false);
    }
    let dirty = git_text(&root, &["status", "--porcelain", "--untracked-files=all"])
        .await?
        .is_none_or(|status| !status.is_empty());
    if dirty {
        return Ok(false);
    }
    // Commits reachable from this worktree's HEAD and from no other ref. The
    // branch is excluded so that it does not vouch for itself, and the refs
    // are named kind by kind rather than with `--all`, which would count this
    // worktree's own HEAD among the alibis.
    let exclusive = git_text(
        &root,
        &[
            "rev-list",
            "--count",
            "HEAD",
            "--not",
            &format!("--exclude={}", tree.branch),
            "--branches",
            "--tags",
            "--remotes",
        ],
    )
    .await?;
    if exclusive.as_deref() != Some("0") {
        return Ok(false);
    }
    checked_output(
        git()
            .args(["worktree", "remove"])
            .arg(&root)
            .current_dir(&tree.original_directory),
        "removing the session worktree",
    )
    .await?;
    checked_output(
        git()
            .args(["branch", "-D", &tree.branch])
            .current_dir(&tree.original_directory),
        "removing the session branch",
    )
    .await?;
    Ok(true)
}

struct WorktreeStart {
    /// The commit-ish `git worktree add` checks out.
    revision: String,
    /// The sentence fragment after "Worktree based on".
    described: String,
}

async fn worktree_start(repo: &Path, base: WorktreeBase) -> Result<WorktreeStart> {
    match base {
        WorktreeBase::CurrentBranch => {
            let name = branch_name(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
            let described = if name == "HEAD" {
                let short = branch_name(repo, &["rev-parse", "--short", "HEAD"]).await?;
                format!("the commit Ducky was started on ({short})")
            } else {
                format!("the branch Ducky was started on ({name})")
            };
            Ok(WorktreeStart {
                revision: "HEAD".into(),
                described,
            })
        }
        WorktreeBase::DefaultBranch => default_branch(repo).await,
    }
}

async fn default_branch(repo: &Path) -> Result<WorktreeStart> {
    if let Some(remote) = git_text(
        repo,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    )
    .await?
    {
        let branch = remote
            .strip_prefix("origin/")
            .unwrap_or(remote.as_str())
            .to_owned();
        return Ok(WorktreeStart {
            revision: remote,
            described: format!("the default branch ({branch})"),
        });
    }
    let configured = git_text(repo, &["config", "--get", "init.defaultBranch"]).await?;
    let mut candidates = Vec::new();
    if let Some(name) = configured {
        candidates.push(name);
    }
    for name in ["main", "master"] {
        if !candidates.iter().any(|candidate| candidate == name) {
            candidates.push(name.to_owned());
        }
    }
    for name in candidates {
        let reference = format!("refs/heads/{name}");
        if git_text(repo, &["rev-parse", "--verify", "--quiet", &reference])
            .await?
            .is_some()
        {
            return Ok(WorktreeStart {
                revision: name.clone(),
                described: format!("the default branch ({name})"),
            });
        }
    }
    bail!(
        "No default branch was found. Set interface.worktree_base to \"current\" to start from the branch Ducky was started on."
    )
}

async fn branch_name(repo: &Path, args: &[&str]) -> Result<String> {
    git_text(repo, args)
        .await?
        .context("git did not name the branch")
}

/// The trimmed stdout of a successful git command, or `None` when git ran and
/// refused. A missing git binary is still an error.
async fn git_text(repo: &Path, args: &[&str]) -> Result<Option<String>> {
    let output = git()
        .args(args)
        .current_dir(repo)
        .output()
        .await
        .context("running git")?;
    if !output.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8(output.stdout).context("git output is not UTF-8")?;
    Ok(Some(text.trim().to_owned()))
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

    /// Removes a lead worktree this manager created, and its branch.
    ///
    /// For the two ends of a `ducky run` that leave nothing worth keeping: the
    /// changes were applied to the checkout, or there were none. A worktree
    /// whose changes the user declined is not removed by anything — it is the
    /// only copy of that work. `--force`, because an integrated worktree still
    /// holds the uncommitted edits that were just copied out of it.
    pub async fn remove(&self, worktree: &Path, branch: &str) -> Result<()> {
        anyhow::ensure!(
            branch.starts_with("ducky/"),
            "refusing to remove {}: {branch} is not a Ducky branch",
            worktree.display()
        );
        checked_output(
            git()
                .args(["worktree", "remove", "--force"])
                .arg(worktree)
                .current_dir(&self.repo),
            "removing the lead worktree",
        )
        .await?;
        checked_output(
            git().args(["branch", "-D", branch]).current_dir(&self.repo),
            "removing the lead branch",
        )
        .await?;
        Ok(())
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

    async fn session(cwd: &Path, id: &str) -> Result<Option<SessionWorktree>> {
        prepare_session(cwd, id, WorktreeBase::DefaultBranch).await
    }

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
        let worktree = session(&project, "session-one").await.unwrap().unwrap();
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
            session(&project, "session-one").await.is_err(),
            "existing work must not be overwritten"
        );
        assert_eq!(
            std::fs::read_to_string(worktree.path.join("answer.txt")).unwrap(),
            "isolated work"
        );
        // Starting another session from a worktree uses the common git store.
        let next = session(&worktree.path, "session-two")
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
        let first = session(temp.path(), id).await.unwrap().unwrap();
        let second = session(temp.path(), "4905b8ac-3d1b-45ff-ba82-ff9af16365e8")
            .await
            .unwrap()
            .unwrap();
        let name = first.path.file_name().unwrap().to_str().unwrap();
        assert_eq!(name.len(), 12);
        assert_eq!(first.branch, format!("ducky/{name}"));
        assert_ne!(first.path, second.path);
        assert!(session(temp.path(), id).await.is_err());
        assert_eq!(
            std::fs::read_to_string(first.path.join("file")).unwrap(),
            "committed"
        );
    }

    #[tokio::test]
    async fn non_git_is_explicitly_absent_and_an_unborn_repository_reports_failure() {
        let temp = tempfile::tempdir().unwrap();
        assert!(session(temp.path(), "plain").await.unwrap().is_none());
        assert!(session(temp.path(), "../escape").await.is_err());
        let repo = repository().await;
        assert!(session(repo.path(), "unborn").await.is_err());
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
        let error = session(&project, "symlink-project").await.unwrap_err();
        assert!(error.to_string().contains("not a regular directory"));
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn a_session_worktree_starts_from_the_default_branch_unless_asked_for_the_current_one() {
        let temp = repository().await;
        std::fs::write(temp.path().join("file"), "on-default\n").unwrap();
        command(temp.path(), &["add", "."]).await;
        command(temp.path(), &["commit", "-qm", "initial"]).await;
        let default_name = git_text(temp.path(), &["rev-parse", "--abbrev-ref", "HEAD"])
            .await
            .unwrap()
            .unwrap();
        command(temp.path(), &["checkout", "-q", "-b", "feature"]).await;
        std::fs::write(temp.path().join("file"), "on-feature\n").unwrap();
        command(temp.path(), &["add", "."]).await;
        command(temp.path(), &["commit", "-qm", "feature"]).await;
        std::fs::write(temp.path().join("file"), "dirty\n").unwrap();

        let from_default =
            prepare_session(temp.path(), "from-default", WorktreeBase::DefaultBranch)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            std::fs::read_to_string(from_default.path.join("file")).unwrap(),
            "on-default\n"
        );
        assert_eq!(
            from_default.base,
            format!("the default branch ({default_name})")
        );
        assert_eq!(
            std::fs::read_to_string(temp.path().join("file")).unwrap(),
            "dirty\n",
            "the checkout Ducky was started in keeps its uncommitted edit"
        );

        let from_current =
            prepare_session(temp.path(), "from-current", WorktreeBase::CurrentBranch)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            std::fs::read_to_string(from_current.path.join("file")).unwrap(),
            "on-feature\n"
        );
        assert_eq!(
            from_current.base,
            "the branch Ducky was started on (feature)"
        );
    }

    async fn committed_repository() -> tempfile::TempDir {
        let temp = repository().await;
        std::fs::write(temp.path().join("file"), "committed\n").unwrap();
        command(temp.path(), &["add", "."]).await;
        command(temp.path(), &["commit", "-qm", "initial"]).await;
        temp
    }

    async fn branches(repo: &Path) -> String {
        git_text(repo, &["branch", "--list", "ducky/*"])
            .await
            .unwrap()
            .unwrap_or_default()
    }

    /// Opening Ducky and closing it again used to leave a worktree and a branch
    /// behind in the repository, every time. A checkout nobody touched goes.
    #[tokio::test]
    async fn an_untouched_session_worktree_is_discarded_with_its_branch() {
        let temp = committed_repository().await;
        let project = temp.path().join("nested");
        std::fs::create_dir_all(&project).unwrap();
        command(temp.path(), &["add", "."]).await;
        let tree = session(&project, "idle").await.unwrap().unwrap();
        assert!(tree.path.is_dir());
        assert!(branches(temp.path()).await.contains(&tree.branch));

        assert!(discard_session(&tree).await.unwrap());

        assert!(!tree.path.exists(), "the worktree was left behind");
        assert!(
            !branches(temp.path()).await.contains(&tree.branch),
            "the branch was left behind"
        );
        assert_eq!(
            std::fs::read_to_string(temp.path().join("file")).unwrap(),
            "committed\n",
            "the checkout Ducky was started in is untouched"
        );
        assert!(
            !discard_session(&tree).await.unwrap(),
            "a worktree that is already gone is nothing to discard"
        );
    }

    /// Work in the worktree — an edit, a new file, a commit of its own — is
    /// somebody's, and it stays whatever the session did.
    #[tokio::test]
    async fn a_session_worktree_with_work_in_it_is_kept() {
        let temp = committed_repository().await;
        let edited = session(temp.path(), "edited").await.unwrap().unwrap();
        std::fs::write(edited.path.join("file"), "changed by hand\n").unwrap();
        assert!(!discard_session(&edited).await.unwrap());
        assert!(edited.path.is_dir());

        let added = session(temp.path(), "added").await.unwrap().unwrap();
        std::fs::write(added.path.join("new.txt"), "untracked\n").unwrap();
        assert!(!discard_session(&added).await.unwrap());
        assert!(added.path.is_dir());

        let committed = session(temp.path(), "committed").await.unwrap().unwrap();
        std::fs::write(committed.path.join("file"), "committed here\n").unwrap();
        command(&committed.path, &["add", "."]).await;
        command(&committed.path, &["commit", "-qm", "work on the branch"]).await;
        assert!(
            !discard_session(&committed).await.unwrap(),
            "a commit that exists on no other branch would be lost"
        );
        assert!(committed.path.is_dir());
        assert!(branches(temp.path()).await.contains(&committed.branch));
    }

    /// The path in a saved conversation is data, and this is the one operation
    /// that deletes a checkout. A record that names the main checkout, or
    /// anything that is not a Ducky worktree on a Ducky branch, is refused.
    #[tokio::test]
    async fn discarding_never_touches_a_checkout_that_is_not_a_ducky_session_worktree() {
        let temp = committed_repository().await;
        let main_checkout = SessionWorktree {
            original_directory: temp.path().to_path_buf(),
            path: temp.path().to_path_buf(),
            branch: "ducky/forged".into(),
            base: String::new(),
        };
        assert!(discard_session(&main_checkout).await.is_err());
        assert!(temp.path().join("file").is_file());

        let foreign_branch = SessionWorktree {
            branch: "main".into(),
            ..session(temp.path(), "real").await.unwrap().unwrap()
        };
        assert!(discard_session(&foreign_branch).await.is_err());
        assert!(foreign_branch.path.is_dir());

        // A plain directory under a convincing name is not a linked worktree.
        let impostor = temp.path().join("ducky-worktrees/impostor");
        std::fs::create_dir_all(&impostor).unwrap();
        std::fs::write(impostor.join("precious"), "mine").unwrap();
        let not_a_worktree = SessionWorktree {
            original_directory: temp.path().to_path_buf(),
            path: impostor.clone(),
            branch: "ducky/impostor".into(),
            base: String::new(),
        };
        assert!(!discard_session(&not_a_worktree).await.unwrap());
        assert!(impostor.join("precious").is_file());
    }

    /// A `ducky run` whose work was applied, or that did no work, leaves no
    /// worktree behind; the branch goes with it.
    #[tokio::test]
    async fn a_lead_worktree_is_removed_with_its_branch() {
        let temp = committed_repository().await;
        let manager = WorktreeManager::discover(temp.path())
            .await
            .unwrap()
            .unwrap();
        let (path, branch) = manager.create("lead").await.unwrap();
        std::fs::write(path.join("file"), "integrated edit\n").unwrap();
        manager.remove(&path, &branch).await.unwrap();
        assert!(!path.exists());
        assert!(!branches(temp.path()).await.contains(&branch));
        assert!(
            manager.remove(&path, "main").await.is_err(),
            "only a Ducky branch may be removed this way"
        );
    }
}
