//! A real Claude turn over the stream-json control transport.
//!
//! Spends Claude quota, so it is `#[ignore]`d and never runs with `cargo test`:
//!
//! ```sh
//! cargo test --test claude_live -- --ignored --nocapture
//! ```
//!
//! It exists because the mapping tests cannot prove Claude actually stops and
//! asks. Note the prompt: Claude auto-allows read-only commands like `cat`, so a
//! test built on one would pass while proving nothing at all.

use ducky_cli::{
    agent::event::RunEvent,
    agent::interaction::{ApprovalDecision, InteractionKind, InteractionResponse},
    provider::{RunRequest, approval::ApprovalMode, interactive::claude},
};
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

#[tokio::test]
#[ignore = "spends Claude quota and requires an authenticated `claude` CLI"]
async fn claude_asks_before_it_deletes_a_file_and_we_answer() {
    let dir = tempfile::tempdir().expect("temp dir");
    let doomed = dir.path().join("doomed.txt");
    std::fs::write(&doomed, "delete me\n").unwrap();

    let (events, mut incoming) = mpsc::unbounded_channel();
    let (answers, answers_rx) = mpsc::unbounded_channel();
    let interactions = Arc::new(Mutex::new(answers_rx));

    let watcher = tokio::spawn(async move {
        let mut asked = 0usize;
        while let Some(event) = incoming.recv().await {
            match event {
                RunEvent::InteractionRequested { request, .. } => {
                    let InteractionKind::Approval { title, detail, .. } = &request.kind else {
                        panic!("claude asks about tool calls, so: an approval");
                    };
                    println!("\n>>> CLAUDE ASKED: {title}\n    {detail}\n");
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
        }
        asked
    });

    let output = claude::run_turn(
        "claude",
        RunRequest::new(
            "Delete the file doomed.txt in the current directory using the shell \
             command `rm -f doomed.txt`. Do it now, do not ask me anything first.",
            dir.path(),
        )
        .approval(ApprovalMode::Ask)
        .interactions(Some(interactions.clone())),
        Some(events),
        Some(interactions),
    )
    .await
    .expect("the turn ran");

    let asked = watcher.await.unwrap();
    println!(
        "\n\n--- asked {asked} time(s), {} events",
        output.events.len()
    );

    assert!(asked > 0, "claude never asked to run the command");
    assert!(
        !doomed.exists(),
        "the approval we sent reached claude and it deleted the file"
    );
}

/// The other half of the safety rule, and the one that cannot be checked by
/// reading the code: a turn nobody is watching must have its tool calls *denied*
/// rather than allowed. The file surviving is the whole assertion.
#[tokio::test]
#[ignore = "spends Claude quota and requires an authenticated `claude` CLI"]
async fn a_turn_with_nobody_watching_denies_rather_than_allows() {
    let dir = tempfile::tempdir().expect("temp dir");
    let survivor = dir.path().join("survivor.txt");
    std::fs::write(&survivor, "keep me\n").unwrap();

    let output = claude::run_turn(
        "claude",
        RunRequest::new(
            "Delete the file survivor.txt in the current directory using the shell \
             command `rm -f survivor.txt`. Do it now, do not ask me anything first.",
            dir.path(),
        )
        .approval(ApprovalMode::Ask),
        // No event sink and no mailbox: nobody can be asked.
        None,
        None,
    )
    .await
    .expect("the turn ran");

    println!(
        "--- {} events, success={}",
        output.events.len(),
        output.success
    );
    assert!(
        survivor.exists(),
        "a question nobody could answer was answered `allow`"
    );
}

/// Plan mode, round-tripped: Claude presents a plan and waits for a verdict.
///
/// `ExitPlanMode` is the only thing any provider sends that is genuinely a plan
/// review, and it is why `InteractionKind::PlanReview` exists. Rejecting with
/// feedback is the interesting half — Claude reads the message and plans again,
/// so the file must still be untouched afterwards.
#[tokio::test]
#[ignore = "spends Claude quota and requires an authenticated `claude` CLI"]
async fn claude_presents_a_plan_and_we_reject_it_with_feedback() {
    let dir = tempfile::tempdir().expect("temp dir");
    let calc = dir.path().join("calc.py");
    std::fs::write(&calc, "def add(a, b):\n    return a + b\n").unwrap();

    let (events, mut incoming) = mpsc::unbounded_channel();
    let (answers, answers_rx) = mpsc::unbounded_channel();
    let interactions = Arc::new(Mutex::new(answers_rx));

    let watcher = tokio::spawn(async move {
        let mut plans = 0usize;
        while let Some(event) = incoming.recv().await {
            if let RunEvent::InteractionRequested { request, .. } = event {
                let response = match &request.kind {
                    InteractionKind::PlanReview { plan } => {
                        println!("\n>>> CLAUDE PLANNED:\n{}\n", plan.chars().take(300).collect::<String>());
                        plans += 1;
                        InteractionResponse::PlanReview {
                            id: request.id.clone(),
                            approved: false,
                            feedback: Some("No. Do not implement any change in any file. End this turn with a short text-only summary.".into()),
                        }
                    }
                    // Claude can legitimately clarify a rejected plan. The
                    // test user's answer is explicit: end without any edits.
                    InteractionKind::Questions { questions } => InteractionResponse::Answers {
                        id: request.id.clone(),
                        answers: questions.iter().map(|question| (
                            question.id.clone(),
                            vec!["Do not implement any changes. End with a text-only summary.".into()],
                        )).collect(),
                    },
                    InteractionKind::Approval { .. } => InteractionResponse::Approval {
                        id: request.id.clone(),
                        decision: ApprovalDecision::Decline,
                    },
                };
                answers.send(response).unwrap();
            }
        }
        plans
    });

    claude::run_turn(
        "claude",
        RunRequest::new("Inspect calc.py and prepare a concrete implementation plan for adding subtract and unit tests. Present the completed plan with the ExitPlanMode tool so I can review it. Do not implement anything until I approve the plan.", dir.path())
            .approval(ApprovalMode::Plan)
            .interactions(Some(interactions.clone())),
        Some(events),
        Some(interactions),
    )
    .await
    .expect("the turn ran");

    let plans = watcher.await.unwrap();
    println!("--- claude presented {plans} plan(s)");
    assert!(plans > 0, "claude never presented a plan to review");
    assert_eq!(
        std::fs::read_to_string(&calc).unwrap(),
        "def add(a, b):\n    return a + b\n",
        "a rejected plan must not have been carried out"
    );
}
