//! Native restores must keep the next prompt on the exact provider session.
use crossterm::event::{KeyCode, KeyModifiers};
use ducky_cli::{
    ProviderId,
    history::{HistoryIndex, VibeHistory},
    trust::Trust,
    ui::harness::{Fixture, Harness},
};
use serde_json::json;

fn native_history(fixture: Fixture) -> Fixture {
    let root = fixture.working_directory().join("native-history");
    let directory = root.join("session_20200101_native-f");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("meta.json"),
        json!({
            "session_id":"native-fixture-session", "title":"Native restore fixture",
            "environment":{"working_directory":fixture.working_directory()},
            "end_time":"2020-01-01T00:00:00Z"
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(directory.join("messages.jsonl"), "{\"role\":\"user\",\"content\":\"Remember SYNTHETIC-RESTORE.\"}\n{\"role\":\"assistant\",\"content\":\"SYNTHETIC-RESTORE\"}\n").unwrap();
    fixture.with_history(HistoryIndex::new(vec![Box::new(VibeHistory::new(root))]))
}

async fn send(ducky: &mut Harness<'_>, text: &str) {
    ducky.type_text(text).await;
    ducky.press(KeyCode::Enter).await;
}

async fn restore_native(ducky: &mut Harness<'_>) {
    send(ducky, "/resume mistral").await;
    ducky.wait_for_history().await;
    ducky.type_text("Native restore fixture").await;
    assert!(
        ducky.text().contains("Native restore fixture"),
        "temporary native chat missing: {}",
        ducky.text()
    );
    ducky.press(KeyCode::Enter).await;
}

#[tokio::test]
async fn native_restore_pins_auto_and_repeated_restores_resume_the_same_provider() {
    let fixture = native_history(Fixture::new().with_directory_trust(Trust::Trusted));
    let (fixture, claude) = fixture.answering(ProviderId::Claude, "wrong provider");
    let (fixture, vibe) = fixture.answering(ProviderId::Mistral, "native continuation");
    let mut ducky = fixture.harness_sized(100, 40);
    send(&mut ducky, "/tier fast").await;
    for question in ["first follow up", "second follow up"] {
        restore_native(&mut ducky).await;
        let frame = ducky.text();
        assert!(
            frame.contains("SYNTHETIC-RESTORE") && frame.contains("1 turn(s)"),
            "{frame}"
        );
        assert!(
            frame.contains("effort Fast"),
            "auto effort was lost: {frame}"
        );
        send(&mut ducky, question).await;
        assert!(
            ducky.text().contains("native continuation"),
            "{}",
            ducky.text()
        );
    }
    for selection in ["/use claude", "/model claude/synthetic-exact-model"] {
        send(&mut ducky, selection).await;
        send(&mut ducky, "must not switch this native conversation").await;
        let frame = ducky.text();
        assert!(
            frame.contains("but claude is locked") && frame.contains("/use auto"),
            "{frame}"
        );
        assert!(frame.contains("native continuation"), "{frame}");
        assert_eq!(ducky.composer(), "must not switch this native conversation");
        ducky
            .press_with(KeyCode::Char('u'), KeyModifiers::CONTROL)
            .await;
    }
    send(&mut ducky, "/use auto").await;
    send(&mut ducky, "third follow up").await;
    assert!(
        claude.prompts().is_empty(),
        "restored Vibe chat silently switched providers"
    );
    assert_eq!(
        vibe.prompts(),
        ["first follow up", "second follow up", "third follow up"]
    );
    assert_eq!(
        vibe.resumes(),
        [
            Some("native-fixture-session".into()),
            Some("native-fixture-session".into()),
            Some("native-fixture-session".into())
        ]
    );
}

#[tokio::test]
async fn a_conflicting_provider_lock_leaves_the_current_conversation_intact() {
    let fixture = native_history(Fixture::new().with_directory_trust(Trust::Trusted));
    let (fixture, _) = fixture.answering(ProviderId::Claude, "previous conversation answer");
    let (fixture, vibe) = fixture.answering(ProviderId::Mistral, "native continuation");
    let mut ducky = fixture.harness_sized(100, 40);
    send(&mut ducky, "/use claude").await;
    send(&mut ducky, "original task").await;
    restore_native(&mut ducky).await;
    let frame = ducky.text();
    assert!(
        frame.contains("Provider selection conflict") && frame.contains("/use auto"),
        "{frame}"
    );
    assert!(
        frame.contains("previous conversation answer"),
        "conflicting restore replaced the conversation: {frame}"
    );
    assert!(
        !frame.contains("SYNTHETIC-RESTORE"),
        "conflicting history was applied: {frame}"
    );
    send(&mut ducky, "/use auto").await;
    restore_native(&mut ducky).await;
    send(&mut ducky, "continue in Vibe").await;
    assert_eq!(vibe.resumes(), [Some("native-fixture-session".into())]);
}

#[tokio::test]
async fn native_restore_uses_its_recorded_project_and_rejects_a_missing_directory() {
    for available in [true, false] {
        let fixture = native_history(Fixture::new());
        let recorded = fixture.working_directory().join("recorded-native-project");
        if available {
            std::fs::create_dir_all(&recorded).unwrap();
        }
        let meta = fixture
            .working_directory()
            .join("native-history/session_20200101_native-f/meta.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&meta).unwrap()).unwrap();
        value["environment"]["working_directory"] = json!(recorded);
        std::fs::write(meta, value.to_string()).unwrap();
        let mut ducky = fixture.harness_sized(100, 40);
        restore_native(&mut ducky).await;
        if available {
            assert!(ducky.text().contains("Chat restored"));
            send(&mut ducky, "/rename Recorded native project").await;
            let summaries = fixture.store().recent_conversations(None, 10).unwrap();
            let conversation = fixture.store().load_conversation(&summaries[0].id).unwrap();
            assert_eq!(conversation.cwd, recorded);
            assert!(conversation.worktree.is_none());
            assert_eq!(
                conversation.native_session(ProviderId::Mistral),
                Some("native-fixture-session")
            );
        } else {
            let frame = ducky.text();
            assert!(frame.contains("Chat directory unavailable"), "{frame}");
            assert!(
                !frame.contains("SYNTHETIC-RESTORE"),
                "missing project replaced conversation: {frame}"
            );
        }
    }
}

fn saved_provider_chain(fixture: &Fixture, providers: &[ProviderId]) {
    use ducky_cli::{
        agent::tree::AgentRun,
        provider::metadata::ModelIdentity,
        session::{Conversation, Turn},
    };
    let mut conversation = Conversation::new(fixture.working_directory().to_owned());
    conversation.name = Some("Provider chain fixture".into());
    for (index, provider) in providers.iter().enumerate() {
        let mut run = AgentRun::restored(*provider, format!("answer {index}"));
        run.session_id = Some(format!("{provider}-fixture"));
        run.root.model = Some(ModelIdentity {
            id: format!("{provider}-model"),
            display_name: format!("Retained {provider}"),
        });
        conversation.record(Turn::new(format!("question {index}"), vec![run]));
    }
    fixture.store().save_conversation(&conversation).unwrap();
}

async fn restore_provider_chain(ui: &mut Harness<'_>) {
    send(ui, "/resume").await;
    ui.wait_for_history().await;
    ui.type_text("Provider chain fixture").await;
    ui.press(KeyCode::Enter).await;
}

#[tokio::test]
async fn restore_selects_the_last_answering_provider_when_it_has_appeared_before() {
    let fixture = Fixture::new();
    saved_provider_chain(
        &fixture,
        &[ProviderId::Claude, ProviderId::Codex, ProviderId::Claude],
    );
    let mut ui = fixture.harness_sized(120, 40);
    restore_provider_chain(&mut ui).await;
    let frame = ui.text();
    let strip = frame
        .lines()
        .find(|line| line.contains('●') && line.contains("Provider chain fixture"))
        .unwrap();
    assert!(strip.contains("● ○") && strip.contains("Claude"), "{frame}");
    assert!(frame.contains("Retained claude"), "{frame}");
}

#[tokio::test]
async fn fork_rebuilds_the_retained_provider_and_model_in_the_footer() {
    let fixture = Fixture::new();
    saved_provider_chain(
        &fixture,
        &[
            ProviderId::Claude,
            ProviderId::Codex,
            ProviderId::Claude,
            ProviderId::Codex,
        ],
    );
    let mut ui = fixture.harness_sized(120, 40);
    restore_provider_chain(&mut ui).await;
    send(&mut ui, "/fork").await;
    let frame = ui.text();
    assert!(
        frame
            .lines()
            .any(|line| line.trim_start().starts_with("claude / Retained claude")),
        "{frame}"
    );
}
