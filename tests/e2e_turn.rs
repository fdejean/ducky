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

#[tokio::test]
async fn a_failed_review_is_labelled_and_the_primary_answer_remains_restorable() {
    use ducky_cli::{ProviderId, ui::harness::Fixture};
    let (fixture, _) = Fixture::new().answering(ProviderId::Claude, "primary fix complete");
    let (fixture, reviewer) = fixture.answering(ProviderId::Codex, "unused review");
    reviewer.fail_with("reviewer authentication expired");
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("/use claude").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("/review").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("audit for security vulnerabilities").await;
    ducky.press(KeyCode::Enter).await;
    let frame = ducky.text();
    assert!(
        frame.contains("primary fix complete")
            && frame.contains("Review failed")
            && frame.contains("authentication expired"),
        "{frame}"
    );
    ducky.type_text("/agents").await;
    ducky.press(KeyCode::Enter).await;
    let frame = ducky.text();
    assert!(
        frame.contains("failed"),
        "review must not be labelled done: {frame}"
    );
    let store = fixture.store();
    let summaries = store
        .recent_conversations(Some(fixture.working_directory()), 10)
        .unwrap();
    let chat = store.load_conversation(&summaries[0].id).unwrap();
    assert_eq!(chat.turns.len(), 1);
    assert_eq!(
        chat.turns[0].answer().unwrap().state,
        ducky_cli::agent::tree::State::Done
    );
}

#[tokio::test]
async fn a_reviewed_turn_records_both_providers_in_the_isolated_ledger() {
    let (fixture, _) = Fixture::new().answering(ProviderId::Claude, "primary answer");
    let (fixture, reviewer) = fixture.answering(ProviderId::Codex, "independent review");
    let mut ui = fixture.harness_sized(120, 40);
    for text in ["/use claude", "/review", "a small task"] {
        ui.type_text(text).await;
        ui.press(KeyCode::Enter).await;
    }
    let frame = ui.text();
    assert!(
        frame.contains("primary answer") && frame.contains("independent review"),
        "{frame}"
    );
    let rows = ducky_cli::usage::summaries_at(&fixture.usage_database()).unwrap();
    assert_eq!(rows.len(), 2);
    for provider in [ProviderId::Claude, ProviderId::Codex] {
        assert_eq!(
            rows.iter()
                .find(|row| row.provider == provider)
                .unwrap()
                .requests,
            1
        );
    }
    assert_eq!(
        reviewer.modes(),
        [ducky_cli::provider::approval::ApprovalMode::Plan]
    );
}

#[tokio::test]
async fn absent_token_telemetry_is_not_drawn_as_zero() {
    for provider in [ProviderId::Mistral, ProviderId::Cursor] {
        let (fixture, _) = Fixture::new()
            .with_directory_trust(ducky_cli::trust::Trust::Trusted)
            .answering(provider, "done");
        let mut ui = fixture.harness_sized(80, 30);
        for command in [format!("/use {provider}"), "hello".into()] {
            ui.type_text(&command).await;
            ui.press(KeyCode::Enter).await;
        }
        let frame = ui.text();
        assert!(frame.contains("done"), "{frame}");
        assert!(frame.contains("tokens not reported"), "{frame}");
        assert!(!frame.contains("in 0 · out 0"), "{frame}");
        ui.type_text("/usage").await;
        ui.press(KeyCode::Enter).await;
        let frame = ui.text();
        assert!(frame.contains("not reported"), "{frame}");
    }
}

#[tokio::test]
async fn explicitly_reported_zero_tokens_remain_zero() {
    use ducky_cli::agent::event::{AgentPath, RunEvent};
    let (fixture, provider) = Fixture::new()
        .with_directory_trust(ducky_cli::trust::Trust::Trusted)
        .answering(ProviderId::Mistral, "done");
    provider.narrate([RunEvent::Usage {
        path: AgentPath::root(),
        sample: ducky_cli::usage::UsageSample::default(),
    }]);
    let mut ui = fixture.harness_sized(80, 30);
    for command in ["/use mistral", "hello"] {
        ui.type_text(command).await;
        ui.press(KeyCode::Enter).await;
    }
    let frame = ui.text();
    assert!(frame.contains("in 0 · out 0"), "{frame}");
    assert!(!frame.contains("tokens not reported"), "{frame}");
}
