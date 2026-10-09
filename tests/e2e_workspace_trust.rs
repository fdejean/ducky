//! Production startup consent owns input and gates both requests and native CLIs.

use crossterm::event::{KeyCode, KeyModifiers};
use ducky_cli::{ProviderId, trust::Trust, ui::harness::Fixture};

#[tokio::test]
async fn startup_reflex_enter_declines_and_requests_wait_for_explicit_trust() {
    let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "ready");
    let mut app = fixture.harness_sized(80, 24);
    app.require_workspace_trust();
    let frame = app.text();
    assert!(frame.contains("Trust this directory?"), "{frame}");
    assert!(frame.contains("[ ] Don't ask again"), "{frame}");
    assert!(frame.contains("may remember consent"), "{frame}");
    assert!(frame.contains("sandbox settings do not change"), "{frame}");
    app.press(KeyCode::Enter).await;
    app.type_text("inspect this project").await;
    app.press(KeyCode::Enter).await;
    assert!(provider.prompts().is_empty());
    assert!(app.text().contains("Workspace not trusted"));
    assert_eq!(app.composer(), "inspect this project");
    app.press_with(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .await;
    app.type_text("/trust").await;
    app.press(KeyCode::Enter).await;
    app.press(KeyCode::Char('y')).await;
    app.type_text("inspect this project").await;
    app.press(KeyCode::Enter).await;
    assert_eq!(provider.prompts().len(), 1);
    app.require_workspace_trust();
    assert!(!app.text().contains("Trust this directory?"));
}

#[tokio::test]
async fn old_directory_trust_does_not_silently_grant_new_native_consent() {
    let fixture = Fixture::new().with_directory_trust(Trust::Trusted);
    let mut app = fixture.harness_sized(100, 40);
    app.require_workspace_trust();
    assert!(app.text().contains("Trust this directory?"));
    app.press(KeyCode::Char('y')).await;
    app.require_workspace_trust();
    assert!(!app.text().contains("Trust this directory?"));
}

#[tokio::test]
async fn restoring_another_directory_asks_for_that_workspace_before_a_turn() {
    use ducky_cli::session::Conversation;
    let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "must wait");
    let other = fixture.working_directory().join("different-workspace");
    std::fs::create_dir(&other).unwrap();
    let mut conversation = Conversation::new(other);
    conversation.record(ducky_cli::session::Turn::new(
        "prior prompt".into(),
        Vec::new(),
    ));
    conversation.name = Some("Different workspace consent fixture".into());
    fixture.store().save_conversation(&conversation).unwrap();
    let mut app = fixture.harness_sized(110, 40);
    app.require_workspace_trust();
    app.press(KeyCode::Char('y')).await;
    app.type_text("/resume").await;
    app.press(KeyCode::Enter).await;
    app.wait_for_history().await;
    app.type_text("Different workspace consent fixture").await;
    app.press(KeyCode::Enter).await;
    let frame = app.text();
    assert!(frame.contains("Trust this directory?"), "{frame}");
    assert!(frame.contains("different-workspace"), "{frame}");
    app.type_text("xxxx").await;
    assert!(provider.prompts().is_empty());
    assert_eq!(app.composer(), "");
}
