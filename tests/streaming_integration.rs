//! The transcript must fill in while the provider is still working.
//!
//! The unit tests prove that a recorded stream becomes the right tree. They
//! cannot prove that the tree is built *as the provider talks* rather than
//! assembled after it exits — that is a property of the process plumbing, so it
//! is tested against a real child process.
//!
//! The stand-in provider replays a recorded Claude run with a pause between
//! lines, which is what a slow agent looks like from the outside.

use ducky_cli::{
    agent::event::RunEvent,
    config::ProviderConfig,
    provider::{AgentAdapter, CommandAdapter, ProviderId, RunRequest},
};
use std::{path::Path, time::Duration};
use tokio::sync::mpsc;

/// A script that dribbles the fixture out one line at a time.
fn slow_provider(directory: &Path) -> ProviderConfig {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/streams/claude_subagent.jsonl")
        .display()
        .to_string();
    let script = directory.join("slow-provider.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\nwhile IFS= read -r line; do printf '%s\\n' \"$line\"; sleep 0.05; done < {fixture}\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    ProviderConfig {
        enabled: true,
        command: script.display().to_string(),
        args: Vec::new(),
        review_args: Vec::new(),
        strengths: Vec::new(),
        daily_request_limit: None,
    }
}

#[tokio::test]
async fn the_transcript_is_narrated_while_the_provider_is_still_running() {
    let temp = tempfile::tempdir().unwrap();
    let adapter = CommandAdapter::new(ProviderId::Claude, slow_provider(temp.path()));
    let (sink, mut events) = mpsc::unbounded_channel();

    let cwd = temp.path().to_path_buf();
    let run = tokio::spawn(async move {
        adapter
            .execute(RunRequest::new("go", &cwd), Some(sink))
            .await
            .expect("the stand-in provider runs")
    });

    // The first thing the primary says must reach the UI long before the
    // provider is done talking. The fixture has 22 lines at 50ms apart, so a run
    // that only reported at the end could not possibly deliver this yet. A real
    // stream opens with the provider's own hook and protocol chatter, which is
    // not conversation and is not what the transcript is waiting for.
    let first = tokio::time::timeout(Duration::from_millis(1000), async {
        while let Some(event) = events.recv().await {
            if !matches!(event, RunEvent::Note(_)) {
                return event;
            }
        }
        panic!("the provider said nothing");
    })
    .await
    .expect("an event arrives promptly");
    assert!(
        matches!(first, RunEvent::Started { .. }),
        "the run opens by naming the session and model, got {first:?}"
    );
    assert!(
        !run.is_finished(),
        "the narration arrived while the provider was still running"
    );

    // And the sub-agent must be announced as it is spawned, not once the whole
    // run has been parsed.
    let mut spawned_while_running = false;
    let mut saw_agent = false;
    while let Some(event) = events.recv().await {
        if let RunEvent::AgentSpawned { kind, .. } = &event {
            saw_agent = true;
            spawned_while_running = !run.is_finished();
            assert_eq!(kind.as_deref(), Some("Explore"));
        }
    }
    assert!(saw_agent, "the Explore agent was announced");
    assert!(
        spawned_while_running,
        "the sub-agent appeared while the provider was still working, not after"
    );

    let output = run.await.unwrap();
    assert!(output.success);
    assert!(
        !output.events.is_empty(),
        "the raw record is still kept for quota, cost and /details"
    );
}

/// Nobody watching is a supported case: `ducky run` has no UI. The provider must
/// still run to completion and still return its record.
#[tokio::test]
async fn a_run_with_no_listener_still_completes() {
    let temp = tempfile::tempdir().unwrap();
    let adapter = CommandAdapter::new(ProviderId::Claude, slow_provider(temp.path()));
    let output = adapter
        .execute(RunRequest::new("go", temp.path()), None)
        .await
        .expect("the stand-in provider runs");
    assert!(output.success);
    assert_eq!(output.events.len(), 22, "every line is still recorded");
}
