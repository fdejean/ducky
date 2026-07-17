//! Putting a turn's file changes back, using git.
//!
//! # Why git, and not the transcript
//!
//! Ducky already records what each turn changed — [`FileChange`] on the run
//! tree, which feeds the diff viewer. **None of it may be used here.** Those are
//! the provider's *claims*: `edit_scale`'s own doc says "an edit that failed to
//! apply is still an edit the provider announced", and Claude's `Replacement`
//! carries no line numbers at all. A viewer can afford to report a claim and say
//! how sure it is. A thing that writes to your files cannot: reverting an edit
//! that never landed, or missing one that did, is how you lose work.
//!
//! So rewind asks git what actually happened on disk, and the transcript is not
//! consulted. This is also what Ducky already tells people: the trust dialog
//! says that without git "nothing it changed could be undone" and offers
//! `git init` as "the safety net". Building an undo that worked without git
//! would make that warning a lie.
//!
//! [`FileChange`]: crate::agent::event::FileChange
//!
//! # What a rewind is
//!
//! A **checkpoint** is taken before a turn: `git stash create`, which writes the
//! working tree into a dangling commit *without touching the tree, the index, or
//! the stash stack*. When the turn ends, the difference between that commit and
//! the tree is the **patch** — what the turn did, as git saw it — and it is kept
//! with the turn. A rewind is `git apply -R` of that patch.
//!
//! That is why this reverses *only the turn*, and leaves what you wrote
//! afterwards alone. It is also why it is safe to offer at all:
//!
//! - **`git apply` is atomic.** A patch that will not apply cleanly applies
//!   *nothing* and says so, so a conflict with your own later edits is a
//!   sentence rather than a half-reverted file. Verified, not assumed.
//! - **A rewind is itself reversible.** The patch is still there, so undoing the
//!   undo is the same operation without `-R`.
//!
//! # What it does not do, and will not
//!
//! **A file the turn created is left alone.** `git diff` does not see untracked
//! files — not even against a `stash create -u` commit — so a new file is not in
//! the patch and rewind does not remove it. It is *reported* instead.
//!
//! That is a decision, not only a limitation. Reversing a tracked change is
//! recoverable: the patch survives, and re-applying it puts the change back.
//! Deleting a file somebody created is not recoverable by any of this. Given one
//! side of the trade is undoable and the other is not, rewind does the undoable
//! half and names the rest.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{path::Path, process::Stdio};
use tokio::{io::AsyncWriteExt, process::Command};

/// What the working tree looked like before a turn.
///
/// A git object id: either a `stash create` commit of the dirty tree, or `HEAD`
/// when there was nothing to stash — `stash create` prints nothing for a clean
/// tree, which is a fact worth knowing rather than a case to be surprised by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint(pub String);

/// Everything a turn changed, and the files it left behind.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    /// A unified diff of the tracked files, reversible with `git apply -R`.
    /// Empty when the turn changed nothing git can see.
    pub patch: String,
    /// Files that appeared and are not tracked. Reported, never deleted.
    pub created: Vec<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.patch.trim().is_empty() && self.created.is_empty()
    }

    /// The files the patch touches, for a report that says what would move.
    pub fn files(&self) -> Vec<String> {
        self.patch
            .lines()
            .filter_map(|line| line.strip_prefix("+++ b/"))
            .map(str::to_owned)
            .collect()
    }
}

async fn git(cwd: &Path, args: &[&str]) -> Result<std::process::Output> {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .await
        .with_context(|| format!("running git {}", args.join(" ")))
}

/// The untracked files git can see, so the ones a turn adds can be told from the
/// ones that were already lying about.
async fn untracked(cwd: &Path) -> Vec<String> {
    let Ok(output) = git(cwd, &["ls-files", "--others", "--exclude-standard"]).await else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Record what the tree looks like now, before a turn is allowed to change it.
///
/// `None` where there is no git — which is the same directory the trust dialog
/// already warns has no safety net, so rewind is simply the thing that warning
/// was about.
pub async fn checkpoint(cwd: &Path) -> Option<(Checkpoint, Vec<String>)> {
    let stash = git(cwd, &["stash", "create"]).await.ok()?;
    if !stash.status.success() {
        return None; // not a repository, or git is not here
    }
    let id = String::from_utf8_lossy(&stash.stdout).trim().to_owned();
    let id = if id.is_empty() {
        // Nothing to stash: the tree is clean, so HEAD *is* the tree.
        let head = git(cwd, &["rev-parse", "HEAD"]).await.ok()?;
        if !head.status.success() {
            return None; // a repository with no commits yet
        }
        String::from_utf8_lossy(&head.stdout).trim().to_owned()
    } else {
        id
    };
    Some((Checkpoint(id), untracked(cwd).await))
}

/// What changed between a checkpoint and now.
pub async fn changes_since(cwd: &Path, from: &Checkpoint, before: &[String]) -> Result<Changes> {
    let diff = git(cwd, &["diff", "--binary", "--no-ext-diff", &from.0]).await?;
    let created = untracked(cwd)
        .await
        .into_iter()
        .filter(|path| !before.contains(path))
        .collect();
    Ok(Changes {
        patch: String::from_utf8_lossy(&diff.stdout).into_owned(),
        created,
    })
}

/// Put a turn's changes back, or take them away again.
///
/// `reverse` is a rewind; `!reverse` is the redo, which is the same patch the
/// other way round.
///
/// Plain `git apply` rather than `--3way`: three-way needs the blobs in the
/// index, which a working tree with unstaged edits does not have — it fails with
/// "does not match index" on exactly the tree this is for. Plain apply wants an
/// exact context match, which is the stricter and more honest answer: if your
/// own edits overlap the turn's, the reverse does not apply, nothing moves, and
/// you are told.
pub async fn apply(cwd: &Path, patch: &str, reverse: bool) -> Result<()> {
    if patch.trim().is_empty() {
        return Ok(());
    }
    let mut args = vec!["apply"];
    if reverse {
        args.push("-R");
    }
    args.push("-");
    let mut child = Command::new("git")
        .args(&args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running git apply")?;
    child
        .stdin
        .take()
        .context("missing git apply stdin")?
        .write_all(patch.as_bytes())
        .await?;
    let output = child.wait_with_output().await?;
    if !output.status.success() {
        // git's own words. It knows which file and which hunk, and a paraphrase
        // would be a worse sentence about somebody's files.
        anyhow::bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// Whether this directory has the safety net rewind needs.
pub fn available(cwd: &Path) -> bool {
    crate::trust::preflight::is_version_controlled(cwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as Sync;

    /// A real repository. Every claim this module makes is about git's actual
    /// behaviour, and git is the only thing that can be asked about that.
    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for args in [
            vec!["init", "-q", "."],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "Test"],
        ] {
            Sync::new("git")
                .args(&args)
                .current_dir(dir.path())
                .output()
                .unwrap();
        }
        dir
    }

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).unwrap();
    }

    fn read(dir: &Path, name: &str) -> String {
        std::fs::read_to_string(dir.join(name)).unwrap()
    }

    fn commit(dir: &Path) {
        Sync::new("git")
            .args(["add", "-A"])
            .current_dir(dir)
            .output()
            .unwrap();
        Sync::new("git")
            .args(["commit", "-qm", "x"])
            .current_dir(dir)
            .output()
            .unwrap();
    }

    /// The promise: a rewind takes back what the turn did and leaves what you
    /// did afterwards alone.
    #[tokio::test]
    async fn a_rewind_takes_back_the_turn_and_not_your_own_work() {
        let dir = repo();
        let path = dir.path();
        write(path, "f.txt", "one\n");
        commit(path);

        // You are mid-edit when the turn starts. That is not the turn's doing
        // and must survive it.
        write(path, "f.txt", "one\nmine\n");
        let (from, before) = checkpoint(path).await.expect("a repository");

        // The turn edits the same file.
        write(path, "f.txt", "one\nmine\nthe agent's\n");
        let changes = changes_since(path, &from, &before).await.unwrap();
        assert!(changes.patch.contains("the agent's"));
        assert!(
            !changes.patch.contains("+mine"),
            "your line was already there"
        );

        apply(path, &changes.patch, true).await.unwrap();
        assert_eq!(read(path, "f.txt"), "one\nmine\n", "yours stayed");

        // And the rewind is itself reversible.
        apply(path, &changes.patch, false).await.unwrap();
        assert_eq!(read(path, "f.txt"), "one\nmine\nthe agent's\n");
    }

    /// A clean tree has nothing to stash, so `stash create` prints nothing.
    /// Falling back to HEAD is the whole reason this is not a one-liner.
    #[tokio::test]
    async fn a_clean_tree_still_gets_a_checkpoint() {
        let dir = repo();
        let path = dir.path();
        write(path, "f.txt", "one\n");
        commit(path);

        let (from, _) = checkpoint(path)
            .await
            .expect("a clean tree is checkpointable");
        write(path, "f.txt", "one\ntwo\n");
        let changes = changes_since(path, &from, &[]).await.unwrap();

        apply(path, &changes.patch, true).await.unwrap();
        assert_eq!(read(path, "f.txt"), "one\n");
    }

    /// The safety property the whole feature rests on. If your edits overlap the
    /// turn's, the reverse must move *nothing* — a half-reverted file is worse
    /// than a refusal.
    #[tokio::test]
    async fn a_conflict_changes_nothing_and_says_why() {
        let dir = repo();
        let path = dir.path();
        write(path, "f.txt", "a\nb\nc\n");
        commit(path);

        let (from, before) = checkpoint(path).await.unwrap();
        write(path, "f.txt", "a\nAGENT\nc\n");
        let changes = changes_since(path, &from, &before).await.unwrap();

        // You then rewrite the same line yourself.
        write(path, "f.txt", "a\nMINE\nc\n");
        let error = apply(path, &changes.patch, true).await.unwrap_err();

        assert!(
            error.to_string().contains("does not apply"),
            "git says why: {error}"
        );
        assert_eq!(read(path, "f.txt"), "a\nMINE\nc\n", "and nothing moved");
    }

    /// A file the turn created is reported and left. `git diff` cannot see an
    /// untracked file, and deleting one is the only part of this that could not
    /// be undone again.
    #[tokio::test]
    async fn a_created_file_is_reported_rather_than_deleted() {
        let dir = repo();
        let path = dir.path();
        write(path, "f.txt", "one\n");
        commit(path);

        let (from, before) = checkpoint(path).await.unwrap();
        write(path, "new.rs", "fn main() {}\n");
        let changes = changes_since(path, &from, &before).await.unwrap();

        assert_eq!(changes.created, ["new.rs"]);
        assert!(changes.patch.trim().is_empty(), "git diff cannot see it");

        apply(path, &changes.patch, true).await.unwrap();
        assert!(path.join("new.rs").exists(), "and it is still there");
    }

    /// A file that was already lying about untracked is not something the turn
    /// created, and saying it was would send somebody looking for a change that
    /// never happened.
    #[tokio::test]
    async fn a_file_that_was_already_there_is_not_reported_as_new() {
        let dir = repo();
        let path = dir.path();
        write(path, "f.txt", "one\n");
        commit(path);
        write(path, "scratch.txt", "mine, from before\n");

        let (from, before) = checkpoint(path).await.unwrap();
        assert_eq!(before, ["scratch.txt"]);
        let changes = changes_since(path, &from, &before).await.unwrap();
        assert!(changes.created.is_empty());
    }

    /// Somewhere git does not reach is the directory the trust dialog already
    /// warns about. Rewind says so rather than pretending.
    #[tokio::test]
    async fn nowhere_to_rewind_without_git() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!available(dir.path()));
        assert!(checkpoint(dir.path()).await.is_none());
    }

    #[tokio::test]
    async fn the_files_a_patch_touches_are_named() {
        let dir = repo();
        let path = dir.path();
        write(path, "a.txt", "one\n");
        write(path, "b.txt", "one\n");
        commit(path);

        let (from, before) = checkpoint(path).await.unwrap();
        write(path, "a.txt", "two\n");
        write(path, "b.txt", "two\n");
        let changes = changes_since(path, &from, &before).await.unwrap();

        assert_eq!(changes.files(), ["a.txt", "b.txt"]);
    }
}
