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
