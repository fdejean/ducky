//! Independently verify complete consent remains readable in an 80-column frame.
use crossterm::event::KeyCode;
use ducky_cli::{
    session::{Conversation, Turn},
    ui::harness::Fixture,
};

#[tokio::test]
async fn complete_workspace_disclosure_and_buttons_fit_at_80_by_24_with_a_long_path() {
    let fixture = Fixture::new();
    let directory = fixture
        .working_directory()
        .join("project-".repeat(14))
        .join("nested-".repeat(14));
    std::fs::create_dir_all(&directory).unwrap();
    let mut conversation = Conversation::new(directory);
    conversation.name = Some("Long path consent review".into());
    conversation.record(Turn::new("fixture prompt".into(), Vec::new()));
    fixture.store().save_conversation(&conversation).unwrap();
    let mut app = fixture.harness();
    app.type_text("/resume").await;
    app.press(KeyCode::Enter).await;
    app.wait_for_history().await;
    app.type_text("Long path consent review").await;
    app.press(KeyCode::Enter).await;
    app.require_workspace_trust();
    let frame = app.text();
    for disclosure in [
        "Trust this directory?",
        "checkbox off",
        "Tool permissions",
        "sandbox settings",
        "tracked files.",
        "[ ] Don't ask again",
        "Yes, trust it",
        "No",
    ] {
        assert!(
            frame.contains(disclosure),
            "missing {disclosure:?} from 80×24 consent:\n{frame}"
        );
    }
    app.press(KeyCode::Enter).await;
    assert!(
        app.text().contains("Directory not trusted"),
        "reflex Enter did not decline: {}",
        app.text()
    );
}
