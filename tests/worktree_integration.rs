use ducky_cli::worktree::WorktreeManager;
use std::{fs, path::Path};
use tokio::process::Command;

fn git_command() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE");
    command
}

async fn git(dir: &Path, args: &[&str]) {
    let output = git_command()
        .args(args)
        .current_dir(dir)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn repo() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let template = temp.path().join("empty-template");
    fs::create_dir(&template).unwrap();
    git(
        temp.path(),
        &["init", "-q", "--template", template.to_str().unwrap()],
    )
    .await;
    git(temp.path(), &["config", "user.email", "ducky@example.test"]).await;
    git(temp.path(), &["config", "user.name", "Ducky Test"]).await;
    fs::write(temp.path().join("example.txt"), "before\n").unwrap();
    git(temp.path(), &["add", "example.txt"]).await;
    git(temp.path(), &["commit", "-qm", "initial"]).await;
    temp
}

#[tokio::test]
async fn integration_includes_new_files_without_changing_the_worktree_index() {
    let temp = repo().await;
    let manager = WorktreeManager::discover(temp.path())
        .await
        .unwrap()
        .unwrap();
    let (worktree, _) = manager.create("test").await.unwrap();
    fs::write(worktree.join("new file.bin"), [0, 255, 1, 2]).unwrap();
    fs::write(worktree.join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(worktree.join("ignored.txt"), "local only\n").unwrap();
    fs::write(worktree.join("example.txt"), "after\n").unwrap();
    git(&worktree, &["add", "example.txt"]).await;
    let index = git_command()
        .args(["write-tree"])
        .current_dir(&worktree)
        .output()
        .await
        .unwrap();

    let patch = manager.diff(&worktree).await.unwrap();
    manager.apply_to_primary(&patch).await.unwrap();
    assert_eq!(
        fs::read(temp.path().join("new file.bin")).unwrap(),
        [0, 255, 1, 2]
    );
    assert!(!temp.path().join("ignored.txt").exists());
    assert_eq!(
        fs::read_to_string(temp.path().join("example.txt")).unwrap(),
        "after\n"
    );
    let after = git_command()
        .args(["write-tree"])
        .current_dir(&worktree)
        .output()
        .await
        .unwrap();
    assert_eq!(
        index.stdout, after.stdout,
        "diff must not stage provider files"
    );
    git(&worktree, &["ls-files", "--error-unmatch", "example.txt"]).await;
}

#[tokio::test]
async fn integration_includes_committed_and_uncommitted_work_from_the_original_base() {
    let temp = repo().await;
    let manager = WorktreeManager::discover(temp.path())
        .await
        .unwrap()
        .unwrap();
    let (worktree, _) = manager.create("test").await.unwrap();
    fs::write(worktree.join("example.txt"), "committed\n").unwrap();
    git(&worktree, &["add", "."]).await;
    git(&worktree, &["commit", "-qm", "provider work"]).await;
    fs::write(worktree.join("later.txt"), "uncommitted\n").unwrap();

    let patch = manager.diff(&worktree).await.unwrap();
    manager.apply_to_primary(&patch).await.unwrap();
    assert_eq!(
        fs::read_to_string(temp.path().join("example.txt")).unwrap(),
        "committed\n"
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("later.txt")).unwrap(),
        "uncommitted\n"
    );
}

#[tokio::test]
async fn later_worktrees_keep_the_original_base_when_primary_head_moves() {
    let temp = repo().await;
    let manager = WorktreeManager::discover(temp.path())
        .await
        .unwrap()
        .unwrap();
    fs::write(temp.path().join("example.txt"), "later primary commit\n").unwrap();
    git(temp.path(), &["add", "example.txt"]).await;
    git(temp.path(), &["commit", "-qm", "primary moved"]).await;
    let (worktree, _) = manager.create("test").await.unwrap();
    assert_eq!(
        fs::read_to_string(worktree.join("example.txt")).unwrap(),
        "before\n"
    );
    assert!(manager.diff(&worktree).await.unwrap().is_empty());
}

#[tokio::test]
async fn conflicting_integration_leaves_every_file_and_the_primary_index_untouched() {
    let temp = repo().await;
    fs::write(temp.path().join("other.txt"), "before\n").unwrap();
    git(temp.path(), &["add", "."]).await;
    git(temp.path(), &["commit", "-qm", "second file"]).await;
    let manager = WorktreeManager::discover(temp.path())
        .await
        .unwrap()
        .unwrap();
    let (worktree, _) = manager.create("test").await.unwrap();
    fs::write(worktree.join("example.txt"), "agent\n").unwrap();
    fs::write(worktree.join("other.txt"), "agent\n").unwrap();
    let patch = manager.diff(&worktree).await.unwrap();
    fs::write(temp.path().join("example.txt"), "mine\n").unwrap();
    git(temp.path(), &["add", "example.txt"]).await;
    let index = git_command()
        .args(["write-tree"])
        .current_dir(temp.path())
        .output()
        .await
        .unwrap();

    assert!(manager.apply_to_primary(&patch).await.is_err());
    assert_eq!(
        fs::read_to_string(temp.path().join("example.txt")).unwrap(),
        "mine\n"
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("other.txt")).unwrap(),
        "before\n"
    );
    let after = git_command()
        .args(["write-tree"])
        .current_dir(temp.path())
        .output()
        .await
        .unwrap();
    assert!(after.status.success(), "no unmerged entries may remain");
    assert_eq!(index.stdout, after.stdout);
}

#[tokio::test]
async fn isolates_and_integrates_a_patch() {
    let temp = tempfile::tempdir().unwrap();
    let template = temp.path().join("empty-template");
    fs::create_dir(&template).unwrap();
    git(
        temp.path(),
        &["init", "-q", "--template", template.to_str().unwrap()],
    )
    .await;
    git(temp.path(), &["config", "user.email", "ducky@example.test"]).await;
    git(temp.path(), &["config", "user.name", "Ducky Test"]).await;
    fs::write(temp.path().join("example.txt"), "before\n").unwrap();
    git(temp.path(), &["add", "example.txt"]).await;
    git(temp.path(), &["commit", "-qm", "initial"]).await;

    let manager = WorktreeManager::discover(temp.path())
        .await
        .unwrap()
        .unwrap();
    let (worktree, _) = manager.create("test").await.unwrap();
    fs::write(worktree.join("example.txt"), "after\n").unwrap();
    let patch = manager.diff(&worktree).await.unwrap();
    assert!(patch.contains("+after"));
    manager.apply_to_primary(&patch).await.unwrap();
    assert_eq!(
        fs::read_to_string(temp.path().join("example.txt")).unwrap(),
        "after\n"
    );
}
