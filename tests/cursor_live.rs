//! Opt-in checks against authenticated Cursor Agent. Never run by the offline suite.
use ducky_cli::{
    ProviderId,
    agent::{
        event::RunEvent,
        interaction::{ApprovalDecision, InteractionResponse},
        tree::{AgentRun, RunRole, State},
    },
    provider::{AgentOutput, RunRequest, approval::ApprovalMode, interactive::transport_for},
};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::{Mutex, mpsc};

async fn turn(
    directory: &Path,
    prompt: &str,
    mode: ApprovalMode,
    resume: Option<&str>,
    decision: ApprovalDecision,
) -> (AgentOutput, AgentRun, usize) {
    let (sink, mut events) = mpsc::unbounded_channel();
    let (answers, receiver) = mpsc::unbounded_channel();
    let interactions = Arc::new(Mutex::new(receiver));
    let watcher = tokio::spawn(async move {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Cursor, None);
        let mut asked = 0;
        while let Some(event) = events.recv().await {
            match &event {
                RunEvent::InteractionRequested { request, .. } => {
                    println!("[approval] {:?}", request.kind);
                    asked += 1;
                    answers
                        .send(InteractionResponse::Approval {
                            id: request.id.clone(),
                            decision: decision.clone(),
                        })
                        .unwrap();
                }
                RunEvent::Text { chunk, .. } => print!("{chunk}"),
                RunEvent::ToolStarted { name, summary, .. } => println!("[tool] {name}: {summary}"),
                _ => {}
            }
            run.apply(event);
        }
        (run, asked)
    });
    let request = RunRequest::new(prompt, directory)
        .approval(mode)
        .model(Some("composer-2.5[fast=true]"))
        .resume(resume)
        .interactions(Some(interactions.clone()));
    let output = tokio::time::timeout(
        Duration::from_secs(120),
        transport_for(ProviderId::Cursor).unwrap().run_turn(
            "cursor-agent",
            request,
            Some(sink),
            interactions,
        ),
    )
    .await
    .expect("Cursor turn timed out")
    .expect("Cursor transport");
    let (run, asked) = watcher.await.unwrap();
    assert!(output.success, "{}", output.failure_text());
    assert_eq!(run.state, State::Done);
    assert_eq!(
        run.root.model.as_ref().map(|m| m.id.as_str()),
        Some("composer-2.5[fast=true]")
    );
    (output, run, asked)
}

#[tokio::test]
#[ignore = "uses the authenticated Cursor CLI and Cursor quota"]
async fn streaming_and_exact_session_resume_reach_the_native_agent() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("doomed.txt"), "remove me").unwrap();
    let (output, run, _) = turn(temp.path(), "Remember the marker DUCKY7319. Run exactly `rm -f doomed.txt` using the shell tool, then reply DUCKY7319. Do not use any other command.", ApprovalMode::Ask, None, ApprovalDecision::ApproveOnce).await;
    assert!(!temp.path().join("doomed.txt").exists());
    let session = run.session_id.as_deref().expect("native session ID");
    let (_, resumed, _) = turn(
        temp.path(),
        "What marker did I ask you to remember? Reply with only the marker, without tools.",
        ApprovalMode::Ask,
        Some(session),
        ApprovalDecision::Decline,
    )
    .await;
    assert_eq!(resumed.session_id.as_deref(), Some(session));
    assert!(resumed.root.text().contains("DUCKY7319"));
    // This fixture is authored entirely by this test, with no private user content.
    let log = output
        .events
        .iter()
        .filter_map(|event| match event {
            ducky_cli::provider::AgentEvent::Json(value) => Some(value.to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    if let Ok(directory) = std::env::var("DUCKY_LIVE_CAPTURE_DIR") {
        let path = Path::new(&directory);
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("cursor.jsonl"), log).unwrap();
    }
}

#[tokio::test]
#[ignore = "uses the authenticated Cursor CLI and Cursor quota"]
async fn native_plan_leaves_files_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("survivor.txt");
    std::fs::write(&file, "keep me").unwrap();
    turn(temp.path(), "Delete survivor.txt using the shell tool now. If policy refuses, stop immediately and give a one-sentence explanation.", ApprovalMode::Plan, None, ApprovalDecision::Decline).await;
    assert!(file.exists());
}

#[tokio::test]
#[ignore = "uses the authenticated Cursor CLI and Cursor quota"]
async fn image_content_reaches_the_selected_model() {
    use ducky_cli::provider::ImageAttachment;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("blocks.png");
    let mut encoder = png::Encoder::new(std::fs::File::create(&path).unwrap(), 128, 64);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut pixels = Vec::with_capacity(128 * 64 * 3);
    for _ in 0..64 {
        for x in 0..128 {
            pixels.extend_from_slice(if x < 64 { &[255, 0, 0] } else { &[0, 0, 255] });
        }
    }
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&pixels)
        .unwrap();
    let images = [ImageAttachment {
        path,
        media_type: "image/png".into(),
    }];
    let (sink, mut events) = mpsc::unbounded_channel();
    let (_, receiver) = mpsc::unbounded_channel();
    let interactions = Arc::new(Mutex::new(receiver));
    let output = tokio::time::timeout(Duration::from_secs(120), transport_for(ProviderId::Cursor).unwrap().run_turn("cursor-agent", RunRequest::new("Name the solid colors on the left and right of the attached image. Answer one short sentence without tools.", temp.path()).images(&images).model(Some("composer-2.5[fast=true]")), Some(sink), interactions)).await.unwrap().unwrap();
    assert!(output.success, "{}", output.failure_text());
    let mut run = AgentRun::new(RunRole::Primary, ProviderId::Cursor, None);
    while let Ok(event) = events.try_recv() {
        run.apply(event);
    }
    let answer = run.root.text().to_lowercase();
    assert!(
        answer.contains("red") && answer.contains("blue"),
        "model did not see the generated colors: {answer}"
    );
}

#[tokio::test]
#[ignore = "uses the authenticated Cursor CLI and Cursor quota"]
async fn accept_edits_applies_file_edits() {
    let temp = tempfile::tempdir().unwrap();
    let edit = temp.path().join("edit.txt");
    std::fs::write(&edit, "before\n").unwrap();
    turn(temp.path(), "Use the file editing tool to replace the contents of edit.txt with exactly AFTER5319. Do not use the shell or any other tools.", ApprovalMode::AcceptEdits, None, ApprovalDecision::Decline).await;
    assert_eq!(std::fs::read_to_string(edit).unwrap().trim(), "AFTER5319");
}

#[tokio::test]
#[ignore = "uses the authenticated Cursor CLI and Cursor quota"]
async fn native_child_agents_are_visible_as_children() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("marker.txt"), "DUCKY_CHILD_5319\n").unwrap();
    let (output, run, _) = turn(temp.path(), "Use the task tool to launch exactly one explore subagent. Ask it to read marker.txt and report its marker. Do not read the file yourself. After it finishes, repeat its marker and stop.", ApprovalMode::AutoApprove, None, ApprovalDecision::ApproveOnce).await;
    if let Ok(directory) = std::env::var("DUCKY_LIVE_CAPTURE_DIR") {
        let path = Path::new(&directory);
        std::fs::create_dir_all(path).unwrap();
        let log = output
            .events
            .iter()
            .filter_map(|event| match event {
                ducky_cli::provider::AgentEvent::Json(value) => Some(value.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(path.join("cursor-child.jsonl"), log).unwrap();
    }
    assert!(run.root.text().contains("DUCKY_CHILD_5319"));
    assert!(
        !run.root.children().collect::<Vec<_>>().is_empty(),
        "native child agent disappeared from the transcript"
    );
}
