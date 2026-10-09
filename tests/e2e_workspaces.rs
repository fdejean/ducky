//! Session history owns the keyboard and restores the chosen checkout.
use crossterm::event::KeyCode;
use ducky_cli::{
    session::Conversation,
    ui::harness::{Fixture, Harness},
    worktree::SessionWorktree,
};

async fn send(ui: &mut Harness<'_>, text: &str) {
    ui.type_text(text).await;
    ui.press(KeyCode::Enter).await;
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
