//! Independent review of deliberate model navigation versus exact native IDs.
use crossterm::event::KeyCode;
use ducky_cli::{ProviderId, trust::Trust, ui::harness::Fixture};

#[tokio::test]
async fn returning_to_the_first_suggestion_is_still_deliberate_selection() {
    let (fixture, provider) = Fixture::new()
        .with_directory_trust(Trust::Trusted)
        .answering(ProviderId::Mistral, "selected model answered");
    let mut ui = fixture.harness_sized(100, 40);
    ui.type_text("/model mistral/dev").await;
    ui.press(KeyCode::Down).await;
    ui.press(KeyCode::Up).await;
    assert!(
        ui.text().contains("› /model mistral/devstral-small"),
        "{}",
        ui.text()
    );
    ui.press(KeyCode::Enter).await;
    assert!(ui.composer().is_empty());
    assert!(ui.text().contains("Devstral"), "{}", ui.text());
    ui.type_text("continue").await;
    ui.press(KeyCode::Enter).await;
    assert_eq!(provider.models(), [Some("devstral-small".into())]);
}

#[tokio::test]
async fn editing_after_navigation_preserves_the_new_exact_native_identifier() {
    let (fixture, provider) = Fixture::new()
        .with_directory_trust(Trust::Trusted)
        .answering(ProviderId::Mistral, "exact alias answered");
    let mut ui = fixture.harness_sized(100, 40);
    ui.type_text("/model mistral/dev").await;
    ui.press(KeyCode::Down).await;
    ui.press(KeyCode::Backspace).await;
    assert_eq!(ui.composer(), "/model mistral/de");
    ui.press(KeyCode::Enter).await;
    ui.type_text("continue").await;
    ui.press(KeyCode::Enter).await;
    assert!(ui.text().contains("exact alias answered"), "{}", ui.text());
    assert_eq!(provider.models(), [Some("de".into())]);
}
