//! A whole turn, from the keyboard.
//!
//! Everything else in `tests/e2e_*.rs` presses keys at an idle interface. This
//! is the one that types a prompt, presses Enter, and lets the turn actually
//! run — routing, the provider, the narration, the transcript, and the record
//! written at the end.
//!
//! The provider is a `ScriptedProvider` through `Orchestrator::with_adapters`,
//! so nothing here needs a CLI on disk, a token, or the network. What it does
//! need is a real answer to arrive and be drawn, which is the whole claim the
//! interface makes.

use crossterm::event::KeyCode;
use ducky_cli::ProviderId;
use ducky_cli::ui::harness::Fixture;

#[tokio::test]
async fn completed_turn_usage_is_recorded_in_the_configured_ledger_and_shown() {
    let (fixture, _) = Fixture::new().answering(ProviderId::Claude, "done");
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("hello").await;
    ducky.press(KeyCode::Enter).await;

    let requests: i64 = fixture
        .usage_database()
        .query_row(
            "SELECT COUNT(*) FROM usage_events WHERE provider = 'claude'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(requests, 1);
    ducky.type_text("/usage").await;
    ducky.press(KeyCode::Enter).await;
    assert!(ducky.text().contains("1 req"), "{}", ducky.text());
}

#[tokio::test]
async fn reviewed_turn_records_both_providers_in_the_configured_ledger() {
    let (fixture, _) = Fixture::new().answering(ProviderId::Claude, "primary answer");
    let (fixture, _) = fixture.answering(ProviderId::Codex, "independent review");
    let mut ducky = fixture.harness_sized(100, 40);
    for message in ["/use claude", "/review", "hello"] {
        ducky.type_text(message).await;
        ducky.press(KeyCode::Enter).await;
    }
    let screen = ducky.text();
    assert!(screen.contains("primary answer"), "{screen}");
    assert!(screen.contains("independent review"), "{screen}");
    let ledger = fixture.usage_database();
    let mut statement = ledger
        .prepare("SELECT provider, COUNT(*) FROM usage_events GROUP BY provider ORDER BY provider")
        .unwrap();
    let requests = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(requests, [("claude".into(), 1), ("codex".into(), 1)]);
}

#[tokio::test]
async fn completed_turn_records_usage_in_the_fixtures_ledger() {
    let (fixture, _) = Fixture::new().answering(ProviderId::Claude, "done");
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("a small task").await;
    ducky.press(KeyCode::Enter).await;
    let usage = ducky_cli::usage::summaries_at(&fixture.usage_database()).unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].provider, ProviderId::Claude);
    assert_eq!(usage[0].requests, 1);
    ducky.type_text("/usage claude").await;
    ducky.press(KeyCode::Enter).await;
    let screen = ducky.text();
    assert!(screen.contains("observed total  1 requests"), "{screen}");
}

#[tokio::test]
async fn streamed_model_survives_completion_when_the_raw_log_does_not_name_it() {
    use ducky_cli::agent::event::RunEvent;
    use ducky_cli::provider::metadata::ModelIdentity;
    let (fixture, provider) = Fixture::new().answering(ProviderId::Codex, "done");
    provider.narrate([RunEvent::Started {
        session_id: Some("native-session".into()),
        model: Some(ModelIdentity {
            id: "actual-provider-model".into(),
            display_name: "Actual model".into(),
        }),
    }]);
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("a small task").await;
    ducky.press(KeyCode::Enter).await;
    let screen = ducky.text();
    assert!(screen.contains("Actual model"), "{screen}");
    let ledger = fixture.usage_database();
    let model: String = ledger
        .query_row("SELECT model FROM usage_events", [], |row| row.get(0))
        .unwrap();
    assert_eq!(model, "Actual model");
}

#[tokio::test]
async fn a_prompt_typed_and_sent_comes_back_answered() {
    let (fixture, claude) = Fixture::new().answering(ProviderId::Claude, "the parser is fixed");
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("fix the parser").await;
    ducky.press(KeyCode::Enter).await;

    let screen = ducky.text();
    assert!(
        screen.contains("fix the parser"),
        "the prompt went into the transcript: {screen}"
    );
    assert!(
        screen.contains("the parser is fixed"),
        "and the provider's answer came back into it: {screen}"
    );
    assert_eq!(
        claude.prompts().len(),
        1,
        "exactly one turn reached the provider, not zero and not two"
    );
    assert!(
        claude.prompts()[0].contains("fix the parser"),
        "and it was handed what the user actually typed: {:?}",
        claude.prompts()[0]
    );
}

#[tokio::test]
async fn sending_clears_the_composer_for_the_next_message() {
    let (fixture, _claude) = Fixture::new().answering(ProviderId::Claude, "done");
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("first thing").await;
    ducky.press(KeyCode::Enter).await;

    assert!(
        ducky.composer().is_empty(),
        "the composer is ready for the next message: {:?}",
        ducky.composer()
    );
}

/// A sent prompt is what the history walk recalls. This is the loop the user
/// actually lives in: ask, read, press Up, edit, ask again.
#[tokio::test]
async fn a_sent_prompt_can_be_recalled_and_sent_again() {
    let (fixture, claude) = Fixture::new().answering(ProviderId::Claude, "done");
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("run the tests").await;
    ducky.press(KeyCode::Enter).await;

    ducky.press(KeyCode::Up).await;
    assert_eq!(
        ducky.composer(),
        "run the tests",
        "Up recalled the prompt that was just sent"
    );

    ducky.press(KeyCode::Enter).await;
    assert_eq!(
        claude.prompts().len(),
        2,
        "sending the recalled prompt ran a second turn"
    );
}

#[tokio::test]
async fn two_turns_both_land_in_the_transcript() {
    let (fixture, claude) = Fixture::new().answering(ProviderId::Claude, "acknowledged");
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("first question").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("second question").await;
    ducky.press(KeyCode::Enter).await;

    let screen = ducky.text();
    assert!(
        screen.contains("first question"),
        "the first turn is still there to scroll back to: {screen}"
    );
    assert!(
        screen.contains("second question"),
        "and the second is below it: {screen}"
    );
    assert_eq!(claude.prompts().len(), 2, "both reached the provider");
}

/// The conversation is written to the store as it goes, so it can be resumed.
/// A turn that answers on screen and records nothing is a turn the user loses.
#[tokio::test]
async fn a_finished_turn_is_recorded_where_resume_will_find_it() {
    let (fixture, _claude) = Fixture::new().answering(ProviderId::Claude, "the parser is fixed");
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("fix the parser").await;
    ducky.press(KeyCode::Enter).await;

    let stored = fixture
        .store()
        .recent_conversations(None, 10)
        .expect("read the conversations back");
    assert!(
        !stored.is_empty(),
        "the turn that just answered was written down"
    );
    assert!(
        stored.iter().any(|summary| summary.turns > 0),
        "and it recorded the turn, not just an empty conversation: {stored:?}"
    );
}

/// `/new` starts again. The transcript clears, and the prompt history with it —
/// but the conversation that was there is already saved, not thrown away.
#[tokio::test]
async fn slash_new_clears_the_transcript_without_losing_what_was_saved() {
    let (fixture, _claude) = Fixture::new().answering(ProviderId::Claude, "done");
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("something to remember").await;
    ducky.press(KeyCode::Enter).await;
    assert!(ducky.text().contains("something to remember"));

    ducky.type_text("/new").await;
    ducky.press(KeyCode::Enter).await;

    assert!(
        !ducky.text().contains("something to remember"),
        "the new conversation starts empty: {}",
        ducky.text()
    );
    let stored = fixture
        .store()
        .recent_conversations(None, 10)
        .expect("read the conversations back");
    assert!(
        !stored.is_empty(),
        "and the old one is still in the store to be resumed"
    );
}
