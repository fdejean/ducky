//! Session history owns the keyboard and restores the chosen checkout, and a
//! session's own checkout exists only between consent and use.
use crossterm::event::KeyCode;
use ducky_cli::{
    ProviderId,
    session::Conversation,
    ui::harness::{Fixture, Harness},
    worktree::SessionWorktree,
};
use std::path::Path;

async fn send(ui: &mut Harness<'_>, text: &str) {
    ui.type_text(text).await;
    ui.press(KeyCode::Enter).await;
}

/// The `ducky/` branches of the fixture repository, as git lists them.
fn ducky_branches(repository: &Path) -> Vec<String> {
    let output = std::process::Command::new("git")
        .args(["branch", "--list", "ducky/*", "--format=%(refname:short)"])
        .current_dir(repository)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

fn session_worktrees(repository: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(repository.join(".git/ducky-worktrees"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default()
}

/// Opening Ducky in a repository used to write a worktree and a branch into it
/// before asking whether Ducky may work there at all — and then leave both
/// behind when the answer was no, or when nothing was ever said. The checkout
/// waits for the answer, and goes if the session was never used.
#[tokio::test]
async fn a_session_worktree_waits_for_consent_and_is_let_go_of_when_unused() {
    let (fixture, _provider) = Fixture::new()
        .with_repository()
        .answering(ProviderId::Claude, "unused");
    let repository = fixture.working_directory().to_path_buf();
    let mut ui = fixture.harness_sized(100, 40);

    ui.start_session_with_worktree().await;
    assert!(ui.text().contains("Trust this directory?"), "{}", ui.text());
    assert!(
        session_worktrees(&repository).is_empty() && ducky_branches(&repository).is_empty(),
        "a worktree was written into a repository the user had not vouched for"
    );
    assert_eq!(ui.current_directory(), repository);

    ui.press(KeyCode::Char('n')).await;
    assert!(ui.text().contains("Directory not trusted"), "{}", ui.text());
    assert!(
        session_worktrees(&repository).is_empty() && ducky_branches(&repository).is_empty(),
        "a declined workspace still got a worktree"
    );

    send(&mut ui, "/trust").await;
    ui.press(KeyCode::Char('y')).await;
    assert!(ui.text().contains("Session worktree"), "{}", ui.text());
    assert_eq!(session_worktrees(&repository).len(), 1);
    assert_eq!(ducky_branches(&repository).len(), 1);
    assert!(
        ui.current_directory()
            .starts_with(repository.join(".git/ducky-worktrees")),
        "the session did not move into its checkout: {}",
        ui.current_directory().display()
    );

    assert_eq!(
        ui.leave().await,
        None,
        "a session nothing was said in is not offered for resumption"
    );
    assert!(
        session_worktrees(&repository).is_empty(),
        "the unused worktree was left behind"
    );
    assert!(
        ducky_branches(&repository).is_empty(),
        "the unused branch was left behind"
    );
    assert!(
        fixture
            .store()
            .recent_conversations(None, 10)
            .unwrap()
            .is_empty(),
        "an unused session was kept as a conversation"
    );
}

/// A session something was said in keeps its checkout and comes back.
#[tokio::test]
async fn a_session_worktree_with_a_conversation_in_it_is_kept_and_resumable() {
    let (fixture, provider) = Fixture::new()
        .with_repository()
        .answering(ProviderId::Claude, "answered in the worktree");
    let repository = fixture.working_directory().to_path_buf();
    let mut ui = fixture.harness_sized(100, 40);
    ui.start_session_with_worktree().await;
    ui.press(KeyCode::Char('y')).await;
    assert_eq!(session_worktrees(&repository).len(), 1);

    send(&mut ui, "hello from the worktree").await;
    assert!(
        ui.text().contains("answered in the worktree"),
        "{}",
        ui.text()
    );
    assert_eq!(
        provider.prompts().len(),
        1,
        "consent for the directory covers its worktree"
    );

    let resume = ui
        .leave()
        .await
        .expect("a conversation was had, so it can be resumed");
    assert_eq!(
        session_worktrees(&repository).len(),
        1,
        "a used worktree was discarded"
    );
    assert_eq!(ducky_branches(&repository).len(), 1);
    assert_eq!(
        fixture
            .store()
            .load_conversation(&resume)
            .unwrap()
            .turns
            .len(),
        1
    );
}

fn saved_workspace(fixture: &Fixture, available: bool) -> Conversation {
    let original = fixture.working_directory().join("other-project");
    let isolated = fixture.working_directory().join("session-checkout");
    std::fs::create_dir_all(&original).unwrap();
    if available {
        std::fs::create_dir_all(&isolated).unwrap();
    }
    let mut conversation = Conversation::new(isolated.clone());
    conversation.name = Some("Persistent workspace fixture".into());
    conversation.worktree = Some(SessionWorktree {
        original_directory: original,
        path: isolated,
        branch: "ducky/session-fixture".into(),
        base: String::new(),
    });
    fixture.store().save_conversation(&conversation).unwrap();
    assert_eq!(
        fixture
            .store()
            .recent_conversations(None, 50)
            .unwrap()
            .len(),
        1
    );
    conversation
}

async fn choose(ui: &mut Harness<'_>) {
    send(ui, "/resume").await;
    ui.wait_for_history().await;
    assert!(
        ui.text().contains("Persistent workspace fixture"),
        "history must include other projects and empty sessions with worktrees: {}",
        ui.text()
    );
    ui.type_text("Persistent workspace fixture").await;
    ui.press(KeyCode::Enter).await;
    assert!(
        ui.text().contains("Where should this session continue?"),
        "{}",
        ui.text()
    );
}

#[tokio::test]
async fn resume_offers_both_directories_and_persists_the_choice() {
    let fixture = Fixture::new();
    let saved = saved_workspace(&fixture, true);
    let mut ui = fixture.harness_sized(100, 40);
    choose(&mut ui).await;
    ui.type_text("characters owned by dialog").await;
    assert!(ui.composer().is_empty());
    ui.press(KeyCode::Down).await;
    ui.press(KeyCode::Enter).await;
    assert!(ui.text().contains("Conversation restored"), "{}", ui.text());
    assert_eq!(
        fixture.store().load_conversation(&saved.id).unwrap().cwd,
        saved.worktree.as_ref().unwrap().original_directory
    );
    choose(&mut ui).await;
    ui.press(KeyCode::Enter).await;
    assert_eq!(
        fixture.store().load_conversation(&saved.id).unwrap().cwd,
        saved.worktree.as_ref().unwrap().path
    );
}

#[tokio::test]
async fn missing_worktree_stays_in_the_dialog_until_original_or_cancel_is_chosen() {
    let fixture = Fixture::new();
    let saved = saved_workspace(&fixture, false);
    let mut ui = fixture.harness_sized(100, 40);
    choose(&mut ui).await;
    ui.press(KeyCode::Enter).await;
    assert!(ui.text().contains("Directory unavailable"), "{}", ui.text());
    ui.press(KeyCode::Down).await;
    ui.press(KeyCode::Enter).await;
    assert!(ui.text().contains("Conversation restored"));
    assert_eq!(
        fixture.store().load_conversation(&saved.id).unwrap().cwd,
        saved.worktree.unwrap().original_directory
    );
    choose(&mut ui).await;
    ui.press(KeyCode::Esc).await;
    assert!(!ui.text().contains("Where should this session continue?"));
    assert!(!ui.quit_requested());
}
