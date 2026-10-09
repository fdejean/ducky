//! Offline child-process checks for abrupt provider shutdown and cancellation.
//! These scripts speak the transport framing and never call an installed CLI.

use ducky_cli::{
    ProviderId,
    agent::event::RunEvent,
    provider::{
        RunRequest,
        approval::ApprovalMode,
        interactive::{acp, claude, codex},
    },
};
use std::path::Path;
use tokio::sync::mpsc;

fn fixture(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/interactive")
        .join(format!("{name}.sh"))
        .display()
        .to_string()
}

async fn turn(
    provider: ProviderId,
    command: &str,
    directory: &Path,
    sink: ducky_cli::provider::EventSink,
) -> anyhow::Result<ducky_cli::provider::AgentOutput> {
    let request =
        RunRequest::new("A local transport test", directory).approval(ApprovalMode::AutoApprove);
    match provider {
        ProviderId::Claude => claude::run_turn(command, request, Some(sink), None).await,
        ProviderId::Codex => codex::run_turn(command, request, Some(sink), None).await,
        ProviderId::Mistral | ProviderId::OpenCode | ProviderId::Cursor => {
            acp::run_turn(command, provider, request, Some(sink), None).await
        }
    }
}

#[tokio::test]
async fn an_interactive_cli_crash_preserves_its_explanation() {
    let temp = tempfile::tempdir().unwrap();
    // Read a request before exiting, so the parent can always write its opening
    // message. The error is on stderr, exactly where real CLIs put it.
    let command = fixture("crashed");
    for provider in ProviderId::ALL {
        let (sink, _events) = mpsc::unbounded_channel();
        let result = turn(provider, &command, temp.path(), sink).await;
        let explanation = match result {
            Ok(output) => {
                assert!(
                    !output.success,
                    "{provider} reported a crashed CLI as a successful answer"
                );
                output.failure_text()
            }
            Err(error) => format!("{error:#}"),
        };
        assert!(
            explanation.contains("authentication expired"),
            "{provider} hid the reason: {explanation}"
        );
    }
}

#[tokio::test]
async fn a_stream_closed_without_a_turn_result_is_a_failed_run() {
    let temp = tempfile::tempdir().unwrap();
    for provider in ProviderId::ALL {
        let command = fixture(provider.as_str());
        let (sink, mut events) = mpsc::unbounded_channel();
        let output = turn(provider, &command, temp.path(), sink).await.unwrap();
        assert!(
            !output.success,
            "{provider} silently accepted an incomplete turn"
        );
        assert!(output.failure_text().contains("before"));
        let mut finished = None;
        while let Ok(event) = events.try_recv() {
            if let RunEvent::Finished { success, .. } = event {
                finished = Some(success);
            }
        }
        assert_eq!(
            finished,
            Some(false),
            "{provider}'s transcript was left successful or spinning"
        );
    }
}

#[tokio::test]
async fn codex_retrying_a_connection_error_does_not_end_the_turn() {
    let temp = tempfile::tempdir().unwrap();
    // Fields grounded in the installed app-server generate-json-schema contract:
    // ErrorNotification.willRetry and TurnCompletedNotification.turn.status.
    let command = fixture("reconnecting");
    let (sink, _events) = mpsc::unbounded_channel();
    let output = turn(ProviderId::Codex, &command, temp.path(), sink)
        .await
        .unwrap();
    assert!(
        output.success,
        "a retryable connection error stopped the turn: {}",
        output.failure_text()
    );
}

#[tokio::test]
async fn codex_failed_turn_completion_is_not_a_success() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture("failed-turn");
    let (sink, _events) = mpsc::unbounded_channel();
    let output = turn(ProviderId::Codex, &command, temp.path(), sink)
        .await
        .unwrap();
    assert!(!output.success, "a failed turn was reported as successful");
    assert!(
        output.failure_text().contains("usage limit reached"),
        "quota failover needs the actual turn failure: {}",
        output.failure_text()
    );
}

#[tokio::test]
async fn vibe_acp_receives_native_plan_and_the_selected_model_before_loading_a_session() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture("selected-vibe");
    let (sink, mut events) = mpsc::unbounded_channel();
    let output = acp::run_turn(
        &command,
        ProviderId::Mistral,
        RunRequest::new("inspect only", temp.path())
            .approval(ApprovalMode::Plan)
            .model(Some("selected-alias"))
            .resume(Some("offline")),
        Some(sink),
        None,
    )
    .await
    .unwrap();
    assert!(output.success, "{}", output.failure_text());
    let mut prose = String::new();
    while let Ok(event) = events.try_recv() {
        if let RunEvent::Text { chunk, .. } = event {
            prose.push_str(&chunk);
        }
    }
    assert_eq!(
        prose, "model selected-alias agent plan",
        "the native process did not receive the requested settings"
    );
}

#[tokio::test]
async fn vibe_resumed_model_pin_is_changed_through_its_advertised_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let received = temp.path().join("model-request.json");
    let command = fixture("model-pin");
    let (sink, _events) = mpsc::unbounded_channel();
    let output = acp::run_turn(
        &command,
        ProviderId::Mistral,
        RunRequest::new("a continuation", temp.path())
            .model(Some("selected-alias"))
            .resume(Some("offline")),
        Some(sink),
        None,
    )
    .await
    .unwrap();
    assert!(output.success);
    let changed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(received).unwrap()).unwrap();
    assert_eq!(changed["method"], "session/set_config_option");
    assert_eq!(changed["params"]["configId"], "model");
    assert_eq!(changed["params"]["value"], "selected-alias");
}

#[tokio::test]
async fn an_unavailable_vibe_model_is_rejected_before_a_prompt_is_sent() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture("unavailable-model");
    let (sink, _events) = mpsc::unbounded_channel();
    let error = acp::run_turn(
        &command,
        ProviderId::Mistral,
        RunRequest::new("do work", temp.path()).model(Some("unavailable-lock")),
        Some(sink),
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("unavailable-lock"));
    assert!(error.to_string().contains("turn was not sent"));
}
