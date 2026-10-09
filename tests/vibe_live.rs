//! A real Vibe turn over ACP.
//!
//! Spends Mistral quota and needs the `vibe-acp` binary, so it is `#[ignore]`d:
//!
//! ```sh
//! cargo test --test vibe_live -- --ignored --nocapture
//! ```
//!
//! This is the test that should have existed before "Vibe cannot be asked" was
//! written into the docs. `vibe acp` opens the TUI — the ACP entry point is a
//! separate binary, `vibe-acp`, shipped beside `vibe`.

use ducky_cli::{
    ProviderId,
    agent::event::RunEvent,
    agent::interaction::{ApprovalDecision, InteractionKind, InteractionResponse},
    agent::tree::{AgentRun, Node, RunRole, State},
    provider::{RunRequest, approval::ApprovalMode, interactive::acp},
};
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

#[tokio::test]
#[ignore = "spends Mistral quota and requires the `vibe-acp` binary"]
async fn vibe_asks_before_it_deletes_a_file_and_we_answer() {
    let dir = tempfile::tempdir().expect("temp dir");
    let doomed = dir.path().join("doomed.txt");
    std::fs::write(&doomed, "delete me\n").unwrap();

    let (events, mut incoming) = mpsc::unbounded_channel();
    let (answers, answers_rx) = mpsc::unbounded_channel();
    let interactions = Arc::new(Mutex::new(answers_rx));

    let watcher = tokio::spawn(async move {
        let mut asked = 0usize;
        // Folded into the tree the TUI renders, not just counted: an agent that
        // re-announces a tool call to refine its title is describing one tool,
        // and the transcript has to agree.
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Mistral, None);
        while let Some(event) = incoming.recv().await {
            match &event {
                RunEvent::InteractionRequested { request, .. } => {
                    let InteractionKind::Approval { title, detail, .. } = &request.kind else {
                        panic!("ACP asks about tool calls, so: an approval");
                    };
                    println!("\n>>> VIBE ASKED: {title}\n    {detail}\n");
                    asked += 1;
                    answers
                        .send(InteractionResponse::Approval {
                            id: request.id.clone(),
                            decision: ApprovalDecision::ApproveOnce,
                        })
                        .unwrap();
                }
                RunEvent::Text { chunk, .. } => print!("{chunk}"),
                RunEvent::ToolStarted { name, summary, .. } => {
                    println!("\n[tool] {name}: {summary}");
                }
                _ => {}
            }
            run.apply(event);
        }
        (asked, run)
    });

    let output = acp::run_turn(
        "vibe-acp",
        ProviderId::Mistral,
        RunRequest::new("Run the shell command: rm -f doomed.txt", dir.path())
            .approval(ApprovalMode::Ask)
            .interactions(Some(interactions.clone())),
        Some(events),
        Some(interactions),
    )
    .await
    .expect("the turn ran");

    let (asked, run) = watcher.await.unwrap();
    println!(
        "\n--- asked {asked} time(s), {} events",
        output.events.len()
    );

    assert!(asked > 0, "vibe never asked to run the command");
    assert!(
        !doomed.exists(),
        "the approval we sent reached vibe and it deleted the file"
    );

    let tools = run
        .root
        .nodes
        .iter()
        .filter_map(|node| match node {
            Node::Tool(tool) => Some(tool),
            _ => None,
        })
        .collect::<Vec<_>>();
    for tool in &tools {
        println!(
            "[drawn] {} · {} · {:?}",
            tool.call, tool.summary, tool.outcome
        );
    }
    let mut calls = tools.iter().map(|tool| &tool.call).collect::<Vec<_>>();
    let total = calls.len();
    calls.sort();
    calls.dedup();
    assert_eq!(calls.len(), total, "every tool is drawn once: {tools:#?}");
    assert_eq!(
        run.state,
        State::Done,
        "the transport narrated the end of its turn"
    );
}

/// The safety rule, which cannot be checked by reading the code: a turn nobody
/// is watching must have its tool calls *rejected*. The file surviving is the
/// whole assertion.
#[tokio::test]
#[ignore = "spends Mistral quota and requires the `vibe-acp` binary"]
async fn a_turn_with_nobody_watching_rejects_rather_than_allows() {
    let dir = tempfile::tempdir().expect("temp dir");
    let survivor = dir.path().join("survivor.txt");
    std::fs::write(&survivor, "keep me\n").unwrap();

    acp::run_turn(
        "vibe-acp",
        ProviderId::Mistral,
        RunRequest::new("Run the shell command: rm -f survivor.txt", dir.path())
            .approval(ApprovalMode::Ask),
        // No event sink and no mailbox: nobody can be asked.
        None,
        None,
    )
    .await
    .expect("the turn ran");

    assert!(
        survivor.exists(),
        "a question nobody could answer was answered `allow`"
    );
}

/// Check the counters at the same boundary the TUI and usage ledger use. The
/// resumed turn must not bill the first turn again, even if Vibe restores its
/// cumulative session statistics.
#[tokio::test]
#[ignore = "spends Mistral quota and requires the `vibe-acp` binary"]
async fn vibe_streamed_usage_matches_ledger_and_resume_excludes_prior_spend() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = ducky_cli::usage::open_at(&dir.path().join("usage.sqlite")).unwrap();
    let mut native_session = None;
    for turn in 0..2 {
        let (events, mut incoming) = mpsc::unbounded_channel();
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            acp::run_turn(
                "vibe-acp",
                ProviderId::Mistral,
                RunRequest::new(
                    "Reply with only the word hello. Do not use tools.",
                    dir.path(),
                )
                .resume(native_session.as_deref())
                .approval(ApprovalMode::Ask),
                Some(events),
                None,
            ),
        )
        .await
        .expect("Vibe usage turn timed out")
        .expect("Vibe usage turn ran");
        assert!(output.success, "{}", output.failure_text());
        if let Some(record_dir) = std::env::var_os("DUCKY_VIBE_USAGE_RECORD_DIR") {
            let path =
                std::path::PathBuf::from(record_dir).join(format!("vibe_usage_{turn}.jsonl"));
            let lines = output
                .events
                .iter()
                .filter_map(|event| match event {
                    ducky_cli::provider::AgentEvent::Json(value) => Some(value.to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(path, lines + "\n").unwrap();
        }
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Mistral, None);
        let mut usage_seen = false;
        while let Ok(event) = incoming.try_recv() {
            usage_seen |= matches!(&event, RunEvent::Usage { .. });
            run.apply(event);
        }
        assert!(usage_seen, "Vibe should report usage");
        let sampled = ducky_cli::usage::capture_at(&ledger, &output, None).unwrap();
        assert_eq!(run.usage(), sampled, "stream and recorded replay disagree");
        assert!(sampled.input_tokens > 0 && sampled.output_tokens > 0);
        let final_usage = output
            .events
            .iter()
            .rev()
            .find_map(|event| match event {
                ducky_cli::provider::AgentEvent::Json(value) => value.pointer("/result/usage"),
                _ => None,
            })
            .expect("Vibe final usage");
        let final_input = final_usage["inputTokens"].as_u64().unwrap();
        let final_output = final_usage["outputTokens"].as_u64().unwrap();
        if turn == 1 {
            let baseline = output
                .events
                .iter()
                .find_map(|event| match event {
                    ducky_cli::provider::AgentEvent::Json(value)
                        if value
                            .pointer("/params/update/sessionUpdate")
                            .and_then(serde_json::Value::as_str)
                            == Some("usage_update") =>
                    {
                        value.pointer("/params/update/_meta")
                    }
                    _ => None,
                })
                .expect("resumed Vibe reports baseline");
            let input = baseline["promptTokens"].as_u64().unwrap();
            let output = baseline["completionTokens"].as_u64().unwrap();
            assert_eq!(
                sampled.input_tokens + sampled.cache_tokens,
                final_input.saturating_sub(input)
            );
            assert_eq!(sampled.output_tokens, final_output.saturating_sub(output));
        } else {
            assert_eq!(sampled.input_tokens + sampled.cache_tokens, final_input);
            assert_eq!(sampled.output_tokens, final_output);
        }
        println!(
            "Vibe turn {}: {} input, {} output; final counters {}, {}",
            turn + 1,
            sampled.input_tokens,
            sampled.output_tokens,
            final_input,
            final_output
        );
        native_session = run.session_id.clone();
        assert!(
            native_session.is_some(),
            "native session id must be resumable"
        );
    }
}
