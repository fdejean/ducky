//! A real Codex turn over the app-server transport.
//!
//! This is the one test that spends subscription quota and talks to a live
//! provider, so it is `#[ignore]`d and never runs with `cargo test`. It exists
//! because everything else about the interactive transport can pass while the
//! feature does not work: fixtures prove the mapping, and only a real turn
//! proves the provider actually stops and asks.
//!
//! ```sh
//! cargo test --test codex_live -- --ignored --nocapture
//! ```

use ducky_cli::{
    ProviderId,
    agent::event::RunEvent,
    agent::interaction::{ApprovalDecision, InteractionKind, InteractionResponse},
    agent::tree::{AgentRun, Node, RunRole, State},
    provider::{RunRequest, approval::ApprovalMode, interactive::codex},
};
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

#[tokio::test]
#[ignore = "spends Codex quota and requires an authenticated `codex` CLI"]
async fn codex_asks_before_it_runs_a_command_and_we_answer() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("hello.txt"), "ducky was here\n").unwrap();

    let (events, mut incoming) = mpsc::unbounded_channel();
    let (answers, answers_rx) = mpsc::unbounded_channel();
    let interactions = Arc::new(Mutex::new(answers_rx));

    // Watch the narration. When Codex asks for something, approve it once — the
    // point of the test is that the question reaches us at all.
    let watcher = tokio::spawn(async move {
        let mut asked = 0usize;
        let mut prose = String::new();
        while let Some(event) = incoming.recv().await {
            match event {
                RunEvent::InteractionRequested { request, .. } => {
                    asked += 1;
                    match &request.kind {
                        InteractionKind::Approval { title, detail, .. } => {
                            println!("\n>>> CODEX ASKED: {title}\n    {detail}\n");
                            answers
                                .send(InteractionResponse::Approval {
                                    id: request.id.clone(),
                                    decision: ApprovalDecision::ApproveOnce,
                                })
                                .unwrap();
                        }
                        InteractionKind::Questions { questions } => {
                            println!("\n>>> CODEX ASKED: {questions:#?}\n");
                            let answered = questions
                                .iter()
                                .map(|q| (q.id.clone(), vec!["yes".to_owned()]))
                                .collect();
                            answers
                                .send(InteractionResponse::Answers {
                                    id: request.id.clone(),
                                    answers: answered,
                                })
                                .unwrap();
                        }
                        InteractionKind::PlanReview { .. } => unreachable!("codex sends none"),
                    }
                }
                RunEvent::Text { chunk, .. } => {
                    print!("{chunk}");
                    prose.push_str(&chunk);
                }
                RunEvent::ToolStarted { name, summary, .. } => {
                    println!("\n[tool] {name}: {summary}");
                }
                _ => {}
            }
        }
        (asked, prose)
    });

    // `Ask` is the only mode that lets Codex ask, and reading a file it can see
    // needs a command it must get approval to run.
    let request = RunRequest::new(
        "Run `cat hello.txt` and tell me exactly what the file says. Do not use any other tool.",
        dir.path(),
    )
    .approval(ApprovalMode::Ask)
    .interactions(Some(interactions.clone()));

    let output = codex::run_turn("codex", request, Some(events), Some(interactions))
        .await
        .expect("the turn ran");

    let (asked, prose) = watcher.await.unwrap();
    println!(
        "\n\n--- asked {asked} time(s), {} events",
        output.events.len()
    );

    assert!(output.success, "the turn completed");
    assert!(
        prose.to_lowercase().contains("ducky was here"),
        "Codex read the file and told us, which it could only do by running the \
         command we approved. It said: {prose:?}"
    );
}

/// What the transcript makes of a real turn.
///
/// The transport can carry every question correctly and still draw nonsense, and
/// it did: the app-server's notifications were fed to the transcoder for `codex
/// exec --json`, which does not speak them. Nothing failed — unrecognised items
/// simply became tool calls. So the screen showed a tool named `userMessage`, a
/// `reasoning` tool that span forever, every command drawn twice, and a run that
/// said "thinking" long after it had answered.
///
/// None of that is visible to a test that stops at [`RunEvent`]s. This one folds
/// the events into the same tree the TUI renders and asserts on what a user would
/// actually see.
#[tokio::test]
#[ignore = "spends Codex quota and requires an authenticated `codex` CLI"]
async fn a_real_turn_draws_each_tool_once_and_stops_saying_it_is_thinking() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("hello.txt"), "ducky was here\n").unwrap();

    let (events, mut incoming) = mpsc::unbounded_channel();
    let (answers, answers_rx) = mpsc::unbounded_channel();
    let interactions = Arc::new(Mutex::new(answers_rx));

    // Build the transcript exactly as the TUI does.
    let watcher = tokio::spawn(async move {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
        while let Some(event) = incoming.recv().await {
            if let RunEvent::InteractionRequested { request, .. } = &event {
                answers
                    .send(InteractionResponse::Approval {
                        id: request.id.clone(),
                        decision: ApprovalDecision::ApproveOnce,
                    })
                    .unwrap();
            }
            run.apply(event);
        }
        run
    });

    let request = RunRequest::new(
        "Run `cat hello.txt` and tell me exactly what the file says. Do not use any other tool.",
        dir.path(),
    )
    .approval(ApprovalMode::Ask)
    .interactions(Some(interactions.clone()));

    codex::run_turn("codex", request, Some(events), Some(interactions))
        .await
        .expect("the turn ran");
    let run = watcher.await.unwrap();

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
        println!("[tool] {} {} {:?}", tool.name, tool.summary, tool.outcome);
    }
    println!("[state] {:?}", run.state);

    assert_eq!(
        run.state,
        State::Done,
        "the run narrated its own ending, so the transcript stops spinning"
    );
    assert!(
        !run.root.text().is_empty(),
        "the agent's prose is prose, not a tool call named `agentMessage`"
    );

    // The user's own prompt and the model's voice are not things Codex "did".
    for forbidden in ["userMessage", "agentMessage", "reasoning", "hookPrompt"] {
        assert!(
            !tools.iter().any(|tool| tool.name == forbidden),
            "`{forbidden}` was drawn as a tool call: {tools:#?}"
        );
    }

    let mut calls = tools.iter().map(|tool| &tool.call).collect::<Vec<_>>();
    let total = calls.len();
    calls.sort();
    calls.dedup();
    assert_eq!(calls.len(), total, "every tool is drawn once: {tools:#?}");
    assert!(
        tools.iter().all(|tool| tool.outcome.is_some()),
        "a finished turn leaves no tool spinning: {tools:#?}"
    );
    assert!(
        run.usage().output_tokens > 0,
        "the turn reported what it cost"
    );
}
