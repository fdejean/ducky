//! OpenCode-specific ACP arbitration, with an offline child and isolated workspace.
#![cfg(unix)]
use ducky_cli::{
    ProviderId,
    provider::{RunRequest, approval::ApprovalMode, interactive::acp},
};
use std::os::unix::fs::PermissionsExt;

fn fixture(directory: &std::path::Path, offered: &str, confirmed: &str) -> std::path::PathBuf {
    let script = directory.join("opencode");
    let initial = serde_json::json!({"id":2,"result":{"sessionId":"offline","configOptions":[
        {"id":"mode","currentValue":"build","options":[{"value":"build"},{"value":"plan"}]},
        {"id":"model","currentValue":"other/default","options":[{"value":offered}]}
    ]}});
    let mode = serde_json::json!({"id":3,"result":{"configOptions":[
        {"id":"mode","currentValue":"build","options":[{"value":"build"}]},
        {"id":"model","currentValue":"other/default","options":[{"value":offered}]}
    ]}});
    let selected = serde_json::json!({"id":4,"result":{"configOptions":[
        {"id":"model","currentValue":confirmed,"options":[{"value":offered}]}
    ]}});
    std::fs::write(&script, format!("#!/bin/sh\nread -r init\necho '{{\"id\":1,\"result\":{{}}}}'\nread -r new\necho '{initial}'\nread -r mode\necho '{mode}'\nread -r model\necho '{selected}'\nif read -r prompt; then touch prompt-was-sent; fi\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    script
}

#[tokio::test]
async fn an_unavailable_model_lock_never_spends_a_prompt() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(temp.path(), "openai/available", "openai/available");
    let error = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::OpenCode,
        RunRequest::new("must not send", temp.path())
            .approval(ApprovalMode::Ask)
            .model(Some("openai/missing")),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("does not advertise"));
    assert!(!temp.path().join("prompt-was-sent").exists());
}

#[tokio::test]
async fn a_model_selection_that_silently_falls_back_is_refused_before_prompting() {
    let temp = tempfile::tempdir().unwrap();
    let command = fixture(temp.path(), "openai/wanted", "other/fallback");
    let error = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::OpenCode,
        RunRequest::new("must not send", temp.path())
            .approval(ApprovalMode::Ask)
            .model(Some("openai/wanted")),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("did not confirm"));
    assert!(!temp.path().join("prompt-was-sent").exists());
}

fn mode_fixture(
    directory: &std::path::Path,
    advertised: &str,
    confirmed: &str,
) -> std::path::PathBuf {
    let script = directory.join("opencode-mode");
    let initial = serde_json::json!({"id":2,"result":{"sessionId":"offline","configOptions":[
        {"id":"mode","currentValue":"build","options":[{"value":advertised}]}
    ]}});
    let selected = serde_json::json!({"id":3,"result":{"configOptions":[
        {"id":"mode","currentValue":confirmed,"options":[{"value":advertised}]}
    ]}});
    std::fs::write(&script, format!("#!/bin/sh\nread -r init\necho '{{\"id\":1,\"result\":{{}}}}'\nread -r new\necho '{initial}'\nread -r mode\necho '{selected}'\nif read -r prompt; then touch prompt-was-sent; fi\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    script
}

#[tokio::test]
async fn plan_missing_from_advertised_modes_never_spends_a_prompt() {
    let temp = tempfile::tempdir().unwrap();
    let command = mode_fixture(temp.path(), "build", "build");
    let error = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::OpenCode,
        RunRequest::new("must not send", temp.path()).approval(ApprovalMode::Plan),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("does not advertise"));
    assert!(!temp.path().join("prompt-was-sent").exists());
}

#[tokio::test]
async fn a_plan_selection_that_stays_in_build_is_refused_before_prompting() {
    let temp = tempfile::tempdir().unwrap();
    let command = mode_fixture(temp.path(), "plan", "build");
    let error = acp::run_turn(
        command.to_str().unwrap(),
        ProviderId::OpenCode,
        RunRequest::new("must not send", temp.path()).approval(ApprovalMode::Plan),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("did not confirm"));
    assert!(!temp.path().join("prompt-was-sent").exists());
}

#[tokio::test]
async fn an_agent_without_image_capability_receives_no_session_or_prompt() {
    let temp = tempfile::tempdir().unwrap();
    let command = temp.path().join("opencode-images");
    std::fs::write(&command, "#!/bin/sh\nread -r init\necho '{\"id\":1,\"result\":{\"agentCapabilities\":{\"promptCapabilities\":{\"image\":false}}}}'\nif read -r next; then touch request-after-handshake; fi\n").unwrap();
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700)).unwrap();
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
        ProviderId::OpenCode,
        RunRequest::new("must not send", temp.path()).images(&images),
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("does not advertise image input"));
    assert!(!temp.path().join("request-after-handshake").exists());
}
