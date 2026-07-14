use ducky_cli::worktree::WorktreeManager;
use std::{fs, path::Path};
use tokio::process::Command;

async fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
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

#[tokio::test]
async fn isolates_and_integrates_a_patch() {
    let temp = tempfile::tempdir().unwrap();
    git(temp.path(), &["init", "-q"]).await;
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
