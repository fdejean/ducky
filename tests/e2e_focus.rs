//! Window focus restores the caret without taking keyboard ownership away.

use crossterm::event::{KeyCode, KeyModifiers};
use ducky_cli::{ProviderId, ui::harness::Fixture};

#[tokio::test]
async fn returning_to_the_window_restores_an_externally_hidden_composer_caret() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 30);
    ducky.type_text("keep this draft").await;
    ducky.press(KeyCode::Left).await;
    let frame = ducky.text();
    assert!(ducky.cursor_visible());
    ducky.lose_window_focus();
    assert!(!ducky.cursor_visible());
    ducky.regain_window_focus();
    assert!(ducky.cursor_visible());
    assert_eq!(ducky.text(), frame);
    ducky.type_text("X").await;
    assert_eq!(ducky.composer(), "keep this drafXt");
}

#[tokio::test]
async fn window_focus_does_not_take_input_from_panels_or_provider_sessions() {
    let (fixture, _) = Fixture::new().answering(ProviderId::Claude, "answered");
    let mut ducky = fixture.harness_sized(140, 32);
    ducky.type_text("first request").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("draft preserved").await;
    ducky.press(KeyCode::F(3)).await;
    assert!(!ducky.cursor_visible());
    ducky.lose_window_focus();
    ducky.regain_window_focus();
    assert!(!ducky.cursor_visible());
    assert!(ducky.text().contains("←/→ choose"));
    ducky.press(KeyCode::Esc).await;
    assert!(ducky.cursor_visible());
    assert_eq!(ducky.composer(), "draft preserved");
    ducky
        .press_with(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .await;
    ducky.type_text("/agents").await;
    ducky.press(KeyCode::Enter).await;
    assert!(!ducky.cursor_visible());
    ducky.lose_window_focus();
    ducky.regain_window_focus();
    assert!(!ducky.cursor_visible());
    ducky.type_text("x").await;
    assert!(ducky.composer().is_empty(), "the panel still owns typing");
    ducky.press(KeyCode::Esc).await;
    assert!(ducky.composer().is_empty());
    assert!(ducky.cursor_visible());
}

#[tokio::test]
async fn focus_return_is_handled_during_a_running_turn_without_stopping_it() {
    let (fixture, provider) = Fixture::new().answering_slowly(
        ProviderId::Claude,
        "completed normally",
        std::time::Duration::from_millis(450),
    );
    let mut ducky = fixture.harness_sized(140, 32);
    ducky.type_text("working request").await;
    for character in "next draft".chars() {
        ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_focus_gained_after(1);
    ducky.queue_key_after(2, KeyCode::F(3), KeyModifiers::NONE);
    ducky.queue_focus_gained_after(2);
    ducky.queue_key_after(3, KeyCode::Esc, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    assert_eq!(ducky.focus_restores(), 2);
    assert!(
        ducky
            .frames()
            .iter()
            .any(|frame| frame.contains("←/→ choose") && !frame.contains("completed normally"))
    );
    assert!(ducky.text().contains("completed normally"));
    assert_eq!(provider.prompts().len(), 1);
    assert_eq!(ducky.composer(), "next draft");
    assert!(ducky.cursor_visible());
}
