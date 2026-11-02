//! Cursor ACP policy and blocking-extension guards, without models or host state.
#![cfg(unix)]

use ducky_cli::{
    ProviderId,
    agent::interaction::{InteractionId, InteractionResponse},
    provider::{RunRequest, approval::ApprovalMode, interactive::acp},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use tokio::sync::{Mutex, mpsc};

fn fixture(directory: &Path, responses: &[Value]) -> std::path::PathBuf {
    let lines: String = responses.iter().map(|value| format!("{value}\n")).collect();
    std::fs::write(directory.join("cursor-responses.jsonl"), lines).unwrap();
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/interactive/cursor_guard.sh")
}

fn requests(directory: &Path) -> Vec<Value> {
    std::fs::read_to_string(directory.join("cursor-requests.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn initialized() -> Value {
    json!({"id":1,"result":{"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":true}}}})
}

fn options(mode: &str, model: &str) -> Value {
    json!([
        {"id":"mode","currentValue":mode,"options":[{"value":"agent"},{"value":"plan"}]},
        {"id":"model","currentValue":model,"options":[{"value":"composer-2.5[fast=false]","name":"composer-2.5"}]}
    ])
}

fn opened() -> Value {
    json!({"id":2,"result":{"sessionId":"fixture-session","configOptions":options("agent","other")}})
}

fn mode_reply(mode: &str) -> Value {
    json!({"id":3,"result":{"configOptions":options(mode,"other")}})
}

fn assert_no_prompt(directory: &Path) {
    assert!(
        requests(directory)
            .iter()
            .all(|value| value.get("method").and_then(Value::as_str) != Some("session/prompt"))
    );
}

#[tokio::test]
async fn cursor_plan_cannot_silently_stay_in_agent_mode() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(temp.path(), &[initialized(), opened(), mode_reply("agent")]);
    let error = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("must not send", temp.path()).approval(ApprovalMode::Plan),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("did not confirm"), "{error:#}");
    assert_no_prompt(temp.path());
}

#[tokio::test]
async fn cursor_missing_plan_is_refused_before_prompting() {
    let temp = tempfile::tempdir().unwrap();
    let mut opened = opened();
    opened["result"]["configOptions"][0]["options"] = json!([{"value":"agent"}]);
    let command = fixture(temp.path(), &[initialized(), opened]);
    let error = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("must not send", temp.path()).approval(ApprovalMode::Plan),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("does not advertise"),
        "{error:#}"
    );
    assert_no_prompt(temp.path());
}

#[tokio::test]
async fn cursor_unavailable_model_never_falls_back() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(temp.path(), &[initialized(), opened(), mode_reply("agent")]);
    let error = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("must not send", temp.path()).model(Some("missing-model")),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("does not advertise"),
        "{error:#}"
    );
    assert_no_prompt(temp.path());
}

#[tokio::test]
async fn cursor_model_alias_resolves_only_to_an_advertised_confirmed_value() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(
        temp.path(),
        &[
            initialized(),
            opened(),
            mode_reply("agent"),
            json!({"id":4,"result":{"configOptions":options("agent","other/fallback")}}),
        ],
    );
    let error = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("must not send", temp.path()).model(Some("composer-2.5")),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("did not confirm"), "{error:#}");
    let requests = requests(temp.path());
    assert_eq!(requests[3]["params"]["value"], "composer-2.5[fast=false]");
    assert_no_prompt(temp.path());
}

#[tokio::test]
async fn cursor_resume_requires_native_session_loading() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(
        temp.path(),
        &[json!({"id":1,"result":{"agentCapabilities":{"loadSession":false}}})],
    );
    let error = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("must not send", temp.path()).resume(Some("old-session")),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("does not load sessions"),
        "{error:#}"
    );
    assert_eq!(requests(temp.path()).len(), 1);
}

fn question() -> Value {
    json!({"jsonrpc":"2.0","id":"question","method":"cursor/ask_question","params":{
        "toolCallId":"q-tool","questions":[{"id":"q1","prompt":"Choose targets","allowMultiple":true,
        "options":[{"id":"api-id","label":"API"},{"id":"ui-id","label":"UI"}]}]
    }})
}

#[tokio::test]
async fn cursor_multiple_choices_return_original_option_ids() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(
        temp.path(),
        &[
            initialized(),
            opened(),
            mode_reply("agent"),
            question(),
            json!({"id":4,"result":{"stopReason":"end_turn"}}),
        ],
    );
    let (events, _received) = mpsc::unbounded_channel();
    let (sender, receiver) = mpsc::unbounded_channel();
    sender
        .send(InteractionResponse::Answers {
            id: InteractionId("\"question\"".into()),
            answers: BTreeMap::from([("q1".into(), vec!["UI".into(), "API".into()])]),
        })
        .unwrap();
    let output = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("ask", temp.path()),
        Some(events),
        Some(Arc::new(Mutex::new(receiver))),
    )
    .await
    .unwrap();
    assert!(output.success);
    let requests = requests(temp.path());
    assert_eq!(
        requests[4]["result"]["outcome"],
        json!({"outcome":"answered","answers":[{"questionId":"q1","selectedOptionIds":["api-id","ui-id"]}]})
    );
}

#[tokio::test]
async fn cursor_unanswered_plan_returns_typed_cancelled_not_a_method_error() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(
        temp.path(),
        &[
            initialized(),
            opened(),
            mode_reply("agent"),
            json!({"id":"plan","method":"cursor/create_plan","params":{"plan":"Inspect, then change.","toolCallId":"p"}}),
            json!({"id":4,"result":{"stopReason":"end_turn"}}),
        ],
    );
    acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("plan", temp.path()),
        None,
        None,
    )
    .await
    .unwrap();
    let requests = requests(temp.path());
    assert_eq!(
        requests[4]["result"],
        json!({"outcome":{"outcome":"cancelled"}})
    );
    assert!(requests[4].get("error").is_none());
}

#[tokio::test]
async fn cursor_malformed_plan_cannot_trigger_the_cli_success_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(
        temp.path(),
        &[
            initialized(),
            opened(),
            mode_reply("agent"),
            json!({"id":"plan","method":"cursor/create_plan","params":{"plan":"","toolCallId":"p"}}),
            json!({"id":4,"result":{"stopReason":"end_turn"}}),
        ],
    );
    acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("plan", temp.path()),
        None,
        None,
    )
    .await
    .unwrap();
    let requests = requests(temp.path());
    assert_eq!(
        requests[4]["result"],
        json!({"outcome":{"outcome":"cancelled"}})
    );
    assert!(requests[4].get("error").is_none());
}

/// An answer naming an option the question never offered is not an answer, and
/// an answer to a *different* question is never applied to this one: it is set
/// aside, and the question stays open until its own answer arrives — here it
/// never does, because the user goes away (the mailbox closes), which is the
/// cancelled turn and the typed cancellation Cursor expects.
#[tokio::test]
async fn cursor_unknown_options_and_wrong_request_ids_are_cancelled() {
    let responses = [
        InteractionResponse::Answers {
            id: InteractionId("\"question\"".into()),
            answers: BTreeMap::from([("q1".into(), vec!["invented".into()])]),
        },
        InteractionResponse::Answers {
            id: InteractionId("another-request".into()),
            answers: BTreeMap::from([("q1".into(), vec!["API".into()])]),
        },
    ];
    for response in responses {
        let temp = tempfile::tempdir().unwrap();
        let command = fixture(
            temp.path(),
            &[
                initialized(),
                opened(),
                mode_reply("agent"),
                question(),
                json!({"id":4,"result":{"stopReason":"end_turn"}}),
            ],
        );
        let (events, _received) = mpsc::unbounded_channel();
        let (sender, receiver) = mpsc::unbounded_channel();
        sender.send(response).unwrap();
        // Nothing else is ever going to be answered: the user is gone.
        drop(sender);
        acp::run_turn(
            command.to_str().unwrap(),
            ProviderId::Cursor,
            RunRequest::new("ask", temp.path()),
            Some(events),
            Some(Arc::new(Mutex::new(receiver))),
        )
        .await
        .unwrap();
        assert_eq!(
            requests(temp.path())[4]["result"],
            json!({"outcome":{"outcome":"cancelled"}})
        );
    }
}

#[tokio::test]
async fn cursor_plan_rejection_preserves_user_feedback() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(
        temp.path(),
        &[
            initialized(),
            opened(),
            mode_reply("agent"),
            json!({"id":"plan","method":"cursor/create_plan","params":{"plan":"Inspect, then change.","toolCallId":"p"}}),
            json!({"id":4,"result":{"stopReason":"end_turn"}}),
        ],
    );
    let (events, _received) = mpsc::unbounded_channel();
    let (sender, receiver) = mpsc::unbounded_channel();
    sender
        .send(InteractionResponse::PlanReview {
            id: InteractionId("\"plan\"".into()),
            approved: false,
            feedback: Some("Keep the existing API.".into()),
        })
        .unwrap();
    acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("plan", temp.path()),
        Some(events),
        Some(Arc::new(Mutex::new(receiver))),
    )
    .await
    .unwrap();
    assert_eq!(
        requests(temp.path())[4]["result"],
        json!({"outcome":{"outcome":"rejected","reason":"Keep the existing API."}})
    );
}

#[tokio::test]
async fn cursor_images_require_the_advertised_capability_before_session_creation() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(
        temp.path(),
        &[json!({"id":1,"result":{"agentCapabilities":{"promptCapabilities":{"image":false}}}})],
    );
    let path = temp.path().join("input.png");
    let file = std::fs::File::create(&path).unwrap();
    let mut encoder = png::Encoder::new(file, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[0, 0, 0, 255])
        .unwrap();
    let images = [ducky_cli::provider::ImageAttachment {
        path,
        media_type: "image/png".into(),
    }];
    let error = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("describe", temp.path()).images(&images),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("does not advertise image input"),
        "{error:#}"
    );
    assert_eq!(requests(temp.path()).len(), 1);
}

fn permission(kind: &str) -> Value {
    json!({"id":"permission","method":"session/request_permission","params":{
        "toolCall":{"toolCallId":"t","title":"Change fixture","kind":kind},
        "options":[
            {"optionId":"allow-once","kind":"allow_once"},
            {"optionId":"allow-always","kind":"allow_always"},
            {"optionId":"reject-once","kind":"reject_once"}
        ]
    }})
}

#[tokio::test]
async fn cursor_session_approval_never_becomes_a_permanent_native_rule() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(
        temp.path(),
        &[
            initialized(),
            opened(),
            mode_reply("agent"),
            permission("execute"),
            json!({"id":4,"result":{"stopReason":"end_turn"}}),
        ],
    );
    let (events, mut received) = mpsc::unbounded_channel();
    let (sender, receiver) = mpsc::unbounded_channel();
    sender
        .send(InteractionResponse::Approval {
            id: InteractionId("\"permission\"".into()),
            decision: ducky_cli::agent::interaction::ApprovalDecision::ApproveForSession,
        })
        .unwrap();
    acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::Cursor,
        RunRequest::new("edit", temp.path()),
        Some(events),
        Some(Arc::new(Mutex::new(receiver))),
    )
    .await
    .unwrap();
    assert_eq!(
        requests(temp.path())[4]["result"]["outcome"]["optionId"],
        "allow-once"
    );
    let mut found = false;
    while let Ok(event) = received.try_recv() {
        if let ducky_cli::agent::event::RunEvent::InteractionRequested { request, .. } = event {
            assert!(matches!(
                request.kind,
                ducky_cli::agent::interaction::InteractionKind::Approval {
                    allow_session: false,
                    ..
                }
            ));
            found = true;
        }
    }
    assert!(found);
}

#[tokio::test]
async fn cursor_accept_edits_does_not_auto_approve_commands() {
    for (kind, expected) in [("edit", "allow-once"), ("execute", "reject-once")] {
        let temp = tempfile::tempdir().unwrap();
        let command = fixture(
            temp.path(),
            &[
                initialized(),
                opened(),
                mode_reply("agent"),
                permission(kind),
                json!({"id":4,"result":{"stopReason":"end_turn"}}),
            ],
        );
        acp::run_turn(
            command.to_str().unwrap(),
            ProviderId::Cursor,
            RunRequest::new("edit", temp.path()).approval(ApprovalMode::AcceptEdits),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            requests(temp.path())[4]["result"]["outcome"]["optionId"],
            expected
        );
    }
}

#[tokio::test]
async fn cursor_auto_approval_does_not_answer_questions_or_accept_plans() {
    for extension in [
        question(),
        json!({"id":"plan","method":"cursor/create_plan","params":{"plan":"Inspect, then change."}}),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let command = fixture(
            temp.path(),
            &[
                initialized(),
                opened(),
                mode_reply("agent"),
                extension,
                json!({"id":4,"result":{"stopReason":"end_turn"}}),
            ],
        );
        acp::run_turn(
            command.to_str().unwrap(),
            ProviderId::Cursor,
            RunRequest::new("work", temp.path()).approval(ApprovalMode::AutoApprove),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            requests(temp.path())[4]["result"],
            json!({"outcome":{"outcome":"cancelled"}})
        );
    }
}
