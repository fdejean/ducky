//! A conversation must survive its provider running out of quota.
//!
//! The unit tests prove each piece: that an exhaustion message is understood,
//! that a cooled-down provider stops being routable, that a provider taking over
//! is handed the conversation. None of them proves that a *turn* does all three
//! — that is a property of the orchestrator driving real child processes, so it
//! is tested against real child processes.
//!
//! Two stand-in providers: one that exits the way a CLI exits when its
//! subscription window is spent, and one that answers. Neither talks to anything.

use ducky_cli::{
    agent::event::RunEvent,
    agent::tree::{AgentRun, RunRole},
    config::{Config, ProviderConfig},
    orchestrator::{ChatRequest, Orchestrator},
    provider::ProviderId,
    provider::catalog::{ModelTier, SelectionMode},
    session::{Conversation, Turn},
    store::Store,
    trust::Trust,
};
use std::path::Path;

/// A provider that reports itself out of quota, as Codex does: a non-zero exit
/// and an explanation on stderr.
fn exhausted_provider(directory: &Path) -> ProviderConfig {
    codex_shaped(script(
        directory,
        "exhausted",
        "echo \"You've hit your usage limit. Try again in 43 minutes.\" >&2\nexit 1\n",
    ))
}

/// Codex resumes through an `exec` subcommand rather than a flag, so its
/// configured command line has to have one — see `provider::resume_args`. A
/// stand-in without it is a misconfigured Codex, not a Codex.
fn codex_shaped(mut config: ProviderConfig) -> ProviderConfig {
    config.args = vec!["exec".into(), "{prompt}".into()];
    config
}

/// A provider that answers, in the stream-json shape Ducky transcodes. It echoes
/// the prompt back inside its answer, which is how these tests see what it was
/// actually told.
fn answering_provider(directory: &Path) -> ProviderConfig {
    script(
        directory,
        "answering",
        "printf '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"claude-session-1\"}\\n'\n\
         printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"told: %s\"}]}}\\n' \"$1\"\n\
         printf '{\"type\":\"result\",\"subtype\":\"success\"}\\n'\n",
    )
}

fn script(directory: &Path, name: &str, body: &str) -> ProviderConfig {
    let path = directory.join(format!("{name}.sh"));
    // Ducky asks a provider for its version to decide whether it is installed, so
    // a stand-in that cannot answer that is a stand-in for a provider that is not
    // there.
    let version_probe = "if [ \"$1\" = \"--version\" ]; then echo '1.0.0'; exit 0; fi\n";
    std::fs::write(&path, format!("#!/bin/sh\n{version_probe}{body}")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    ProviderConfig {
        enabled: true,
        command: path.display().to_string(),
        args: vec!["{prompt}".into()],
        review_args: Vec::new(),
        strengths: Vec::new(),
        daily_request_limit: None,
    }
}

/// Ducky with the given Codex, a Claude that answers, and a directory the user
/// has vouched for.
fn ducky(temp: &Path, codex: ProviderConfig) -> Orchestrator {
    let mut config = Config::default();
    config.providers.clear();
    config.providers.insert(ProviderId::Codex, codex);
    config
        .providers
        .insert(ProviderId::Claude, answering_provider(temp));
    // Nobody reviews: these tests are about the lead changing hands.
    config.routing.adaptive_team = false;
    let store = Store::open_at(temp.join("ducky.db")).unwrap();
    let orchestrator = Orchestrator::with_store(config, true, store);
    // The stand-ins run in a scratch directory, which is not a git checkout, and
    // Codex refuses to work in one that is not. The user answers that question
    // once; see `trust::preflight`.
    orchestrator
        .answer_directory_trust(temp, Trust::Trusted, false)
        .unwrap();
    orchestrator
}

/// A conversation Codex has already served a turn of, so a failover has something
/// to carry across.
fn served_by_codex(cwd: &Path) -> Conversation {
    let mut conversation = Conversation::new(cwd.to_path_buf());
    let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
    run.apply(RunEvent::Started {
        session_id: Some("codex-thread-1".into()),
        model: None,
    });
    run.apply(RunEvent::Text {
        path: Default::default(),
        chunk: "I renamed the lexer".into(),
    });
    conversation.record(Turn::new("fix the parser".into(), vec![run]));
    conversation
}

/// The feature, end to end: Codex runs out of quota mid-turn, Claude takes the
/// conversation over, and — the part that matters — Claude is told what Codex
/// already did, so nothing is lost in the handover.
#[tokio::test]
async fn a_conversation_moves_to_another_provider_and_loses_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let orchestrator = ducky(temp.path(), exhausted_provider(temp.path()));
    let conversation = served_by_codex(temp.path());

    let result = orchestrator
        .chat(ChatRequest::new(&conversation, "now add a test"))
        .await
        .expect("the turn is served by somebody");

    assert_eq!(result.decision.lead, ProviderId::Claude);
    assert_eq!(result.failovers.len(), 1, "codex handed the turn over once");
    assert_eq!(result.failovers[0].from, ProviderId::Codex);
    assert_eq!(result.failovers[0].to, ProviderId::Claude);
    assert!(
        result.failovers[0].reason.contains("usage limit"),
        "the reason is what codex actually said: {:?}",
        result.failovers[0].reason
    );
    assert!(
        orchestrator.cooldowns().contains_key(&ProviderId::Codex),
        "an exhausted provider is left alone until its quota resets"
    );

    // What Claude was actually told. It has never seen this conversation, so it is
    // handed the whole thing rather than resumed into it.
    let answer = result.primary.display_text(false);
    assert!(
        answer.contains("now add a test"),
        "claude was not told what the user asked: {answer}"
    );
    assert!(
        answer.contains("fix the parser") && answer.contains("I renamed the lexer"),
        "claude took over blind — the turn codex served was not carried across: {answer}"
    );
}

/// A locked provider is a decision, not a suggestion. If it runs out of quota,
/// Ducky says so rather than quietly spending a different subscription than the
/// one it was told to spend.
#[tokio::test]
async fn a_locked_provider_running_out_is_reported_rather_than_routed_around() {
    let temp = tempfile::tempdir().unwrap();
    let orchestrator = ducky(temp.path(), exhausted_provider(temp.path()));
    let mut conversation = served_by_codex(temp.path());
    conversation.selection = SelectionMode::Provider {
        provider: ProviderId::Codex,
        tier: ModelTier::Balanced,
    };

    let Err(error) = orchestrator
        .chat(ChatRequest::new(&conversation, "now add a test"))
        .await
    else {
        panic!("a locked provider must not be silently swapped out");
    };

    let error = format!("{error:#}");
    assert!(error.contains("locked"), "{error}");
    assert!(
        error.contains("/use auto"),
        "the user is told how to let Ducky route elsewhere: {error}"
    );
}

/// The failover is only for a provider that ran out of quota. A provider that
/// simply broke must fail the turn, not silently spend a second provider's quota
/// on the same broken request.
#[tokio::test]
async fn an_ordinary_provider_failure_is_not_failed_over() {
    let temp = tempfile::tempdir().unwrap();
    let broken = codex_shaped(script(
        temp.path(),
        "broken",
        "echo 'panicked at src/main.rs' >&2\nexit 1\n",
    ));
    let orchestrator = ducky(temp.path(), broken);
    let conversation = served_by_codex(temp.path());

    let Err(error) = orchestrator
        .chat(ChatRequest::new(&conversation, "now add a test"))
        .await
    else {
        panic!("a broken provider fails the turn instead of being failed over");
    };

    assert!(
        format!("{error:#}").contains("panicked"),
        "the user is told what actually went wrong: {error:#}"
    );
    assert!(
        !orchestrator.cooldowns().contains_key(&ProviderId::Codex),
        "a provider that crashed has not run out of quota"
    );
}

/// Closing Ducky is not losing the conversation: it comes back out of the store
/// with its turns and the provider sessions behind it.
#[tokio::test]
async fn the_conversation_is_still_there_after_ducky_exits() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open_at(temp.path().join("ducky.db")).unwrap();
    store
        .save_conversation(&served_by_codex(temp.path()))
        .unwrap();
    drop(store);

    // A second Ducky, opened later against the same store.
    let store = Store::open_at(temp.path().join("ducky.db")).unwrap();
    let listed = store.recent_conversations(Some(temp.path()), 10).unwrap();

    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].title, "fix the parser");
    let restored = store.load_conversation(&listed[0].id).unwrap();
    assert_eq!(restored.turns.len(), 1);
    assert_eq!(
        restored.turns[0].answer().unwrap().root.text(),
        "I renamed the lexer"
    );
    assert_eq!(
        restored.native_session(ProviderId::Codex),
        Some("codex-thread-1"),
        "the provider session behind the conversation survives the restart"
    );
}

/// A provider can exhaust its quota after changing a file. Its replacement
/// needs the interrupted turn's own account, not just preceding complete turns.
#[tokio::test]
async fn quota_handover_preserves_work_from_the_interrupted_turn() {
    let temp = tempfile::tempdir().unwrap();
    let progress_file = temp.path().join("progress.txt");
    let exhausted = codex_shaped(script(
        temp.path(),
        "partially-done",
        &format!(
            "printf 'ONLY-ONCE' >> '{}'\n\
             echo '{{\"type\":\"item.completed\",\"item\":{{\"id\":\"msg1\",\"type\":\"agent_message\",\"text\":\"I appended ONLY-ONCE to progress.txt. This action is complete.\"}}}}'\n\
             echo \"You've hit your usage limit. Try again in 43 minutes.\" >&2\nexit 1\n",
            progress_file.display()
        ),
    ));
    let orchestrator = ducky(temp.path(), exhausted);
    let conversation = served_by_codex(temp.path());
    let result = orchestrator
        .chat(ChatRequest::new(
            &conversation,
            "append the marker once and report it",
        ))
        .await
        .unwrap();
    assert_eq!(result.decision.lead, ProviderId::Claude);
    let asked = result.primary.display_text(false);
    assert!(
        asked.contains("This action is complete"),
        "successor lost work from the current turn: {asked}"
    );
    assert!(
        asked.contains("Inspect the current files"),
        "successor was not told to check existing edits: {asked}"
    );
    assert!(
        asked.contains("I renamed the lexer"),
        "preceding conversation was lost: {asked}"
    );
    assert_eq!(std::fs::read_to_string(progress_file).unwrap(), "ONLY-ONCE");
    assert_eq!(
        conversation.turns.len(),
        1,
        "interrupted attempts must not become completed stored turns"
    );
}

#[tokio::test]
async fn restarting_ducky_resumes_the_exact_native_session_without_replaying_history() {
    let temp = tempfile::tempdir().unwrap();
    let ledger = temp.path().join("ducky.db");
    let conversation = served_by_codex(temp.path());
    let store = Store::open_at(ledger.clone()).unwrap();
    store.save_conversation(&conversation).unwrap();
    drop(store);
    let arguments = temp.path().join("arguments.txt");
    let codex = codex_shaped(script(
        temp.path(),
        "resuming",
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\necho '{{\"type\":\"thread.started\",\"thread_id\":\"codex-thread-1\"}}'\necho '{{\"type\":\"item.completed\",\"item\":{{\"id\":\"m1\",\"type\":\"agent_message\",\"text\":\"continued\"}}}}'\n",
            arguments.display()
        ),
    ));
    let restarted = ducky(temp.path(), codex);
    let reopened = Store::open_at(ledger.clone())
        .unwrap()
        .load_conversation(&conversation.id)
        .unwrap();
    let result = restarted
        .chat(ChatRequest::new(&reopened, "now add a test"))
        .await
        .unwrap();
    assert_eq!(result.decision.lead, ProviderId::Codex);
    let received = std::fs::read_to_string(arguments).unwrap();
    assert!(
        received.contains("resume\ncodex-thread-1\n"),
        "native continuation was lost across restart: {received}"
    );
    assert!(received.contains("now add a test"));
    assert!(
        !received.contains("I renamed the lexer"),
        "native context was replayed into its own session: {received}"
    );
}
