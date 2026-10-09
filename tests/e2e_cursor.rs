//! Cursor remains a real provider without claiming ACP chats are native TUI chats.
use crossterm::event::{KeyCode, KeyModifiers};
use ducky_cli::{ProviderId, agent::event::RunEvent, trust::Trust, ui::harness::Fixture};
use std::time::Duration;

#[tokio::test]
async fn unsupported_native_takeover_does_not_cancel_a_cursor_turn() {
    for strip in [false, true] {
        let fixture = Fixture::new().with_directory_trust(Trust::Trusted);
        let (fixture, provider) = fixture.answering_slowly(
            ProviderId::Cursor,
            "Cursor completed safely",
            Duration::from_millis(400),
        );
        provider.narrate([RunEvent::Started {
            session_id: Some("cursor-acp-fixture".into()),
            model: None,
        }]);
        let mut ui = fixture.harness_sized(100, 40);
        ui.type_text("/use cursor").await;
        ui.press(KeyCode::Enter).await;
        ui.type_text("working request").await;
        if strip {
            ui.queue_key_after(1, KeyCode::F(3), KeyModifiers::NONE);
            ui.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
        } else {
            ui.queue_key_after(1, KeyCode::Char('o'), KeyModifiers::CONTROL);
        }
        ui.press(KeyCode::Enter).await;
        assert!(
            ui.text().contains("Cursor completed safely"),
            "{}",
            ui.text()
        );
        assert!(
            ui.frames().iter().any(|frame| frame.contains("Ducky only")),
            "native availability must be honest before the answer"
        );
        assert!(ui.native_handoffs().is_empty());
        assert_eq!(provider.prompts(), ["working request"]);
    }
}

#[tokio::test]
async fn recorded_cursor_subagent_can_be_unfolded_without_flattening_its_prose() {
    let fixture = Fixture::new().with_directory_trust(Trust::Trusted);
    let (fixture, provider) = fixture.answering(ProviderId::Cursor, "Parent done");
    let mut transcoder = ducky_cli::transcode::acp();
    let mut events = Vec::new();
    for line in include_str!("fixtures/streams/cursor_child_acp.jsonl").lines() {
        transcoder.line(line, &mut events);
    }
    provider.narrate(events);
    let mut ui = fixture.harness_sized(100, 60);
    ui.type_text("/use cursor").await;
    ui.press(KeyCode::Enter).await;
    ui.type_text("inspect synthetic marker with a child").await;
    ui.press(KeyCode::Enter).await;
    assert!(ui.text().contains("generalPurpose"), "{}", ui.text());
    assert_eq!(
        ui.text().matches("DUCKY_CHILD_5319").count(),
        1,
        "{}",
        ui.text()
    );
    ui.type_text("/details thinking").await;
    ui.press(KeyCode::Enter).await;
    assert_eq!(
        ui.text().matches("DUCKY_CHILD_5319").count(),
        4,
        "{}",
        ui.text()
    );
}
