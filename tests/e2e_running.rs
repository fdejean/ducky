//! The keyboard while a turn is in flight.
//!
//! Ducky reads the keyboard from two places. `App::key` reads it when nothing is
//! happening; a running turn reads it itself, on a 100ms tick, because `App::key`
//! does not run again until the turn it started has finished. Those two readers
//! answer the same keys and have to answer them the same way — a Ctrl+C that
//! clears the draft when idle must not exit when a provider happens to be
//! thinking.
//!
//! Every test here needs the turn to still be running when the key arrives, so
//! the provider is asked to take longer than a tick, and keys are
//! [`queue_key`](ducky_cli::ui::harness::Harness::queue_key)d before Enter
//! rather than pressed after it.

use crossterm::event::{KeyCode, KeyModifiers};
use ducky_cli::ProviderId;
use ducky_cli::ui::harness::Fixture;
use std::time::Duration;

/// Long enough that the run loop ticks several times before the answer lands,
/// short enough that the suite does not notice.
const SLOW: Duration = Duration::from_millis(400);

#[tokio::test]
async fn esc_stops_a_turn_before_its_answer_arrives() {
    let (fixture, claude) =
        Fixture::new().answering_slowly(ProviderId::Claude, "too late to matter", SLOW);
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("something long-running").await;
    // On the tick after the turn is under way, not the one before it: the
    // ticker's first tick fires before the provider has been asked anything.
    ducky.queue_key_after(1, KeyCode::Esc, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;

    let screen = ducky.text();
    assert!(
        !screen.contains("too late to matter"),
        "the turn was abandoned, so its answer never reached the transcript: {screen}"
    );
    assert_eq!(
        claude.prompts().len(),
        1,
        "the turn did start — this is a cancellation, not a send that never happened"
    );
}

/// A cancelled turn leaves the interface usable. This is the part that goes
/// wrong quietly: the run is abandoned but the interface still believes a
/// provider is working, so every later key is read by a loop with nothing to
/// wait for.
#[tokio::test]
async fn a_cancelled_turn_hands_the_keyboard_back() {
    let (fixture, _claude) =
        Fixture::new().answering_slowly(ProviderId::Claude, "never arrives", SLOW);
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("cancel me").await;
    ducky.queue_key_after(1, KeyCode::Esc, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    assert!(
        !ducky.text().contains("never arrives"),
        "the turn really was cancelled, so what follows is about a cancelled one: {}",
        ducky.text()
    );

    ducky.type_text("after").await;
    assert_eq!(
        ducky.composer(),
        "after",
        "typing goes to the composer again once the turn is gone"
    );
}

/// Enter during a turn queues the message instead of starting a second one on
/// top of it — and the queued message goes out when the turn ends.
#[tokio::test]
async fn a_message_typed_during_a_turn_is_sent_after_it() {
    let (fixture, claude) = Fixture::new().answering_slowly(ProviderId::Claude, "answered", SLOW);
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("the first question").await;
    for character in "the second question".chars() {
        ducky.queue_key(KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_key(KeyCode::Enter, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;

    let prompts = claude.prompts();
    assert_eq!(
        prompts.len(),
        2,
        "the queued message went out on its own, after the turn it was typed during: {prompts:?}"
    );
    assert!(
        prompts[0].contains("the first question"),
        "in order: {prompts:?}"
    );
    assert!(
        prompts[1].contains("the second question"),
        "in order: {prompts:?}"
    );
}

/// Ctrl+C means the same thing to both readers. It clears the draft; it does not
/// exit, and it does not stop the turn — Esc is what stops the turn.
///
/// The two readers used to decide this separately, which is how they came to
/// disagree in the first place.
#[tokio::test]
async fn ctrl_c_during_a_turn_clears_the_draft_rather_than_exiting() {
    let (fixture, _claude) = Fixture::new().answering_slowly(ProviderId::Claude, "answered", SLOW);
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("the question").await;
    for character in "a draft I change my mind about".chars() {
        ducky.queue_key(KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    ducky.press(KeyCode::Enter).await;

    assert!(
        !ducky.quit_requested(),
        "one Ctrl+C is not an exit, whether or not a provider is running"
    );
    assert!(
        ducky.composer().is_empty(),
        "it cleared the draft that was being typed over the turn: {:?}",
        ducky.composer()
    );
    assert!(
        ducky.text().contains("answered"),
        "and left the turn itself alone — Esc stops a turn, Ctrl+C does not: {}",
        ducky.text()
    );
}

/// Ctrl+D leaves, from inside a turn as much as from outside it. It is the one
/// key that outranks everything, so a user is never trapped by a provider that
/// will not finish.
#[tokio::test]
async fn ctrl_d_leaves_even_with_a_provider_running() {
    let (fixture, _claude) = Fixture::new().answering_slowly(ProviderId::Claude, "unused", SLOW);
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("something long-running").await;
    ducky.queue_key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    ducky.press(KeyCode::Enter).await;

    assert!(
        ducky.quit_requested(),
        "Ctrl+D asked to leave, and the running turn did not veto it"
    );
}

#[tokio::test]
async fn scrolling_during_a_turn_survives_its_completion() {
    let answer = (0..100)
        .map(|n| format!("new answer {n:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (fixture, _) = Fixture::new().answering_slowly(ProviderId::Claude, answer, SLOW);
    let mut ducky = fixture.harness_sized(80, 24);
    ducky.seed_prompts((0..60).map(|n| format!("older message {n:02}")));
    ducky.type_text("keep working").await;
    for _ in 0..4 {
        ducky.queue_key_after(1, KeyCode::PageUp, KeyModifiers::NONE);
    }
    ducky.press(KeyCode::Enter).await;
    let screen = ducky.text();
    let oldest_visible = |frame: &str| {
        frame
            .lines()
            .filter_map(|line| line.trim().strip_prefix("older message "))
            .filter_map(|number| number.split_whitespace().next()?.parse::<usize>().ok())
            .min()
    };
    let anchored = ducky
        .frames()
        .iter()
        .filter_map(|frame| oldest_visible(frame))
        .min()
        .unwrap();
    assert_eq!(
        oldest_visible(&screen),
        Some(anchored),
        "appending 100 answer lines moved the older row being read: {screen}"
    );
    assert!(
        screen.contains("older message"),
        "scrolled history: {screen}"
    );
    assert!(
        !screen.contains("new answer"),
        "completion must not snap to the bottom: {screen}"
    );
    ducky.press_times(KeyCode::PageDown, 100).await;
    assert!(
        ducky.text().contains("new answer"),
        "the answer remains reachable: {}",
        ducky.text()
    );
}

#[tokio::test]
async fn slash_completion_opens_and_closes_the_agents_panel_during_a_turn() {
    let (fixture, _) =
        Fixture::new().answering_slowly(ProviderId::Claude, "finished normally", SLOW);
    let mut ducky = fixture.harness();
    ducky.type_text("keep working").await;
    for character in "/agen".chars() {
        ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_key_after(1, KeyCode::Tab, KeyModifiers::NONE);
    ducky.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
    ducky.queue_key_after(2, KeyCode::Esc, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    let screen = ducky.text();
    assert!(
        screen.contains("finished normally"),
        "Esc closed the panel, leaving the turn running: {screen}"
    );
    assert!(!screen.contains("Request cancelled"), "{screen}");
}

#[tokio::test]
async fn details_reveals_a_finished_subagent_while_the_primary_keeps_working() {
    use ducky_cli::agent::event::{AgentPath, RunEvent};
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "primary answer", SLOW);
    let path = AgentPath::root().child("explorer");
    provider.narrate([
        RunEvent::AgentSpawned {
            path: path.clone(),
            kind: Some("Explore".into()),
            label: "inspect scrolling".into(),
            prompt: None,
            model: None,
        },
        RunEvent::Text {
            path: path.clone(),
            chunk: "subagent found the keyboard bug".into(),
        },
        RunEvent::AgentFinished { path },
    ]);
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("keep working").await;
    for character in "/details thinking".chars() {
        ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    let screen = ducky.text();
    assert!(
        screen.contains("subagent found the keyboard bug"),
        "the collapsed agent can be inspected: {screen}"
    );
    assert!(screen.contains("primary answer"), "{screen}");
    assert!(
        ducky
            .frames()
            .iter()
            .any(|frame| frame.contains("subagent found the keyboard bug")
                && !frame.contains("primary answer")),
        "the child was visible before the primary finished"
    );
}

#[tokio::test]
async fn switching_to_plan_restarts_with_the_plan_policy_and_prompt() {
    use ducky_cli::provider::approval::ApprovalMode;
    let (fixture, provider) = Fixture::new().answering_slowly(ProviderId::Claude, "planned", SLOW);
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("investigate scrolling").await;
    ducky.queue_key_after(1, KeyCode::BackTab, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    assert_eq!(provider.modes(), [ApprovalMode::Ask, ApprovalMode::Plan]);
    let prompts = provider.prompts();
    assert!(
        prompts[1].contains("Plan mode: research and propose, do not act"),
        "{prompts:?}"
    );
    assert!(ducky.text().contains("planned"), "{}", ducky.text());
}

#[tokio::test]
async fn switching_to_auto_approve_unblocks_repeated_permission_requests() {
    use ducky_cli::agent::{
        event::{AgentPath, RunEvent},
        interaction::{InteractionId, InteractionKind, InteractionRequest},
    };
    use ducky_cli::provider::approval::ApprovalMode;
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "tools finished", SLOW);
    provider.narrate((0..3).map(|n| RunEvent::InteractionRequested {
        path: AgentPath::root(),
        request: InteractionRequest {
            id: InteractionId(format!("permission-{n}")),
            kind: InteractionKind::Approval {
                title: "Approve tool call?".into(),
                detail: "synthetic edit".into(),
                allow_session: false,
            },
        },
    }));
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("do the work").await;
    for _ in 0..3 {
        ducky.queue_key_after(1, KeyCode::BackTab, KeyModifiers::NONE);
    }
    tokio::time::timeout(Duration::from_secs(5), ducky.press(KeyCode::Enter))
        .await
        .expect("auto-approve must not remain blocked on permissions");
    assert_eq!(
        provider.modes(),
        [ApprovalMode::Ask, ApprovalMode::AutoApprove]
    );
    let screen = ducky.text();
    assert!(screen.contains("tools finished"), "{screen}");
    assert!(!screen.contains("waiting on you"), "{screen}");
}

#[tokio::test]
async fn leaving_plan_restarts_and_resumes_the_interrupted_session() {
    use ducky_cli::agent::event::RunEvent;
    use ducky_cli::provider::approval::ApprovalMode;
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "work completed", SLOW);
    provider.narrate([RunEvent::Started {
        session_id: Some("interrupted-session".into()),
        model: None,
    }]);
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.press(KeyCode::BackTab).await;
    ducky.type_text("implement the fix").await;
    for _ in 0..2 {
        ducky.queue_key_after(1, KeyCode::BackTab, KeyModifiers::NONE);
    }
    ducky.press(KeyCode::Enter).await;
    assert_eq!(
        provider.modes(),
        [ApprovalMode::Plan, ApprovalMode::AutoApprove]
    );
    assert_eq!(
        provider.resumes(),
        [None, Some("interrupted-session".into())]
    );
    let prompts = provider.prompts();
    assert!(
        !prompts[1].contains("Plan mode: research and propose, do not act"),
        "the old plan instruction must not constrain the restarted turn: {prompts:?}"
    );
    let store = fixture.store();
    let chats = store
        .recent_conversations(Some(fixture.working_directory()), 10)
        .unwrap();
    assert_eq!(chats.len(), 1);
    let chat = store.load_conversation(&chats[0].id).unwrap();
    assert_eq!(chat.turns.len(), 1, "a restart is still one user turn");
    let answer = chat.turns[0].answer().unwrap();
    assert_eq!(
        answer.state,
        ducky_cli::agent::tree::State::Done,
        "restoring must select the completed attempt"
    );
    assert!(ducky.text().contains("work completed"), "{}", ducky.text());
}

#[tokio::test]
async fn slash_menu_is_visible_before_the_provider_finishes() {
    let (fixture, _) = Fixture::new().answering_slowly(ProviderId::Claude, "answer arrived", SLOW);
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("keep working").await;
    ducky.queue_key_after(1, KeyCode::Char('/'), KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    assert!(
        ducky.frames().iter().any(|frame| frame.contains("commands")
            && frame.contains("/status")
            && !frame.contains("answer arrived")),
        "slash suggestions must be painted during the turn"
    );
}

#[tokio::test]
async fn a_transport_error_settles_the_run_and_returns_the_keyboard() {
    let (fixture, provider) = Fixture::new().answering_slowly(ProviderId::Claude, "unused", SLOW);
    provider.fail_with("thread already has an active writer");
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("test failure").await;
    ducky.press(KeyCode::Enter).await;
    let frame = ducky.text();
    assert!(
        frame.contains("Request failed") && frame.contains("active writer"),
        "{frame}"
    );
    assert!(
        !frame.contains("thinking"),
        "failed run must not spin: {frame}"
    );
    ducky.type_text("next question").await;
    assert_eq!(ducky.composer(), "next question");
}

#[tokio::test]
async fn escape_dismisses_midturn_suggestions_before_cancelling_the_provider() {
    let (fixture, _) = Fixture::new().answering_slowly(ProviderId::Claude, "still working", SLOW);
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("keep working").await;
    ducky.queue_key_after(1, KeyCode::Char('/'), KeyModifiers::NONE);
    ducky.queue_key_after(2, KeyCode::Esc, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    let frame = ducky.text();
    assert!(
        frame.contains("still working"),
        "closing suggestions cancelled the turn: {frame}"
    );
    assert!(
        !frame.contains("/status"),
        "suggestions stayed open: {frame}"
    );
    assert_eq!(
        ducky.composer(),
        "/",
        "dismissing suggestions preserves the draft"
    );
}

#[tokio::test]
async fn agents_panel_reports_working_instead_of_selecting_during_a_turn() {
    let (fixture, _) = Fixture::new().answering_slowly(ProviderId::Claude, "done later", SLOW);
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("keep working").await;
    for character in "/agents".chars() {
        ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    assert!(
        ducky.frames().iter().any(|frame| frame.contains("State")
            && frame.contains("working")
            && !frame.contains("selecting")
            && !frame.contains("done later")),
        "working state never reached the live panel"
    );
}

#[tokio::test]
async fn answering_an_approval_clears_waiting_status_while_work_continues() {
    use ducky_cli::agent::{
        event::{AgentPath, RunEvent},
        interaction::{InteractionId, InteractionKind, InteractionRequest},
    };
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "done later", SLOW);
    provider.narrate([RunEvent::InteractionRequested {
        path: AgentPath::root(),
        request: InteractionRequest {
            id: InteractionId("approval".into()),
            kind: InteractionKind::Approval {
                title: "Approve tool call?".into(),
                detail: "synthetic edit".into(),
                allow_session: false,
            },
        },
    }]);
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("keep working").await;
    ducky.queue_key_after(1, KeyCode::Right, KeyModifiers::NONE);
    ducky.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
    for character in "/agents".chars() {
        ducky.queue_key_after(2, KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_key_after(2, KeyCode::Enter, KeyModifiers::NONE);
    tokio::time::timeout(Duration::from_secs(5), ducky.press(KeyCode::Enter))
        .await
        .expect("answer must unblock the provider");
    assert!(
        ducky.frames().iter().any(|frame| frame.contains("State")
            && frame.contains("working")
            && !frame.contains("waiting on you")
            && !frame.contains("done later")),
        "answered approval left the live panel waiting"
    );
}

#[tokio::test]
async fn a_second_escape_stops_the_turn_after_suggestions_are_dismissed() {
    let (fixture, _) = Fixture::new().answering_slowly(ProviderId::Claude, "too late", SLOW);
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("keep working").await;
    ducky.queue_key_after(1, KeyCode::Char('/'), KeyModifiers::NONE);
    ducky.queue_key_after(2, KeyCode::Esc, KeyModifiers::NONE);
    ducky.queue_key_after(3, KeyCode::Esc, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    let frame = ducky.text();
    assert!(
        frame.contains("Request cancelled"),
        "second Esc must cancel: {frame}"
    );
    assert!(
        !frame.contains("too late"),
        "cancelled answer arrived: {frame}"
    );
    assert_eq!(ducky.composer(), "/");
}

#[tokio::test]
async fn reported_tokens_update_before_the_answer_and_are_not_added_again_at_finish() {
    use ducky_cli::{
        agent::event::{AgentPath, RunEvent},
        usage::UsageSample,
    };
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "TOKEN-ANSWER-FINISHED", SLOW);
    provider.narrate([
        RunEvent::Usage {
            path: AgentPath::root(),
            sample: UsageSample {
                input_tokens: 120,
                cache_tokens: 30,
                output_tokens: 7,
                ..UsageSample::default()
            },
        },
        RunEvent::Usage {
            path: AgentPath::root(),
            sample: UsageSample {
                output_tokens: 5,
                ..UsageSample::default()
            },
        },
        // An unannounced child is discarded by the domain and must not affect
        // the footer even though a provider emitted a usage-shaped event.
        RunEvent::Usage {
            path: AgentPath::root().child("unknown"),
            sample: UsageSample {
                output_tokens: 999,
                ..UsageSample::default()
            },
        },
    ]);
    let mut ducky = fixture.harness_sized(100, 30);
    for (prior_answers, (input, expected)) in [
        ("first token turn", "in 150 · out 12"),
        ("second token turn", "in 300 · out 24"),
    ]
    .into_iter()
    .enumerate()
    {
        let previous_frames = ducky.frames().len();
        ducky.type_text(input).await;
        ducky.press(KeyCode::Enter).await;
        assert!(
            ducky.frames()[previous_frames..]
                .iter()
                .any(|frame| frame.contains(expected)
                    && frame.matches("TOKEN-ANSWER-FINISHED").count() == prior_answers),
            "reported token counts were hidden until completion"
        );
        assert!(
            ducky.text().contains(expected),
            "tokens were added twice or lost: {}",
            ducky.text()
        );
    }
}

#[tokio::test]
async fn fork_recounts_retained_turn_tokens_and_new_resets_them() {
    use ducky_cli::{
        agent::event::{AgentPath, RunEvent},
        usage::UsageSample,
    };
    let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "token answer");
    provider.narrate([RunEvent::Usage {
        path: AgentPath::root(),
        sample: UsageSample {
            input_tokens: 100,
            output_tokens: 10,
            ..UsageSample::default()
        },
    }]);
    let mut ducky = fixture.harness_sized(100, 40);
    for prompt in ["first task", "second task", "/fork"] {
        ducky.type_text(prompt).await;
        ducky.press(KeyCode::Enter).await;
    }
    assert!(
        ducky.text().contains("in 100 · out 10"),
        "fork retained unrelated turn tokens: {}",
        ducky.text()
    );
    assert_eq!(ducky.composer(), "second task");
    ducky
        .press_with(KeyCode::Char('u'), KeyModifiers::CONTROL)
        .await;
    ducky.type_text("/new").await;
    ducky.press(KeyCode::Enter).await;
    assert!(
        ducky.text().contains("tokens not reported"),
        "new retained old session tokens: {}",
        ducky.text()
    );
}

#[tokio::test]
async fn a_model_selected_mid_turn_applies_to_the_next_prompt() {
    let (fixture, claude) = Fixture::new()
        .with_directory_trust(ducky_cli::trust::Trust::Trusted)
        .answering_slowly(ProviderId::Claude, "first answer", SLOW);
    let (fixture, mistral) = fixture.answering(ProviderId::Mistral, "second answer");
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("first prompt").await;
    for character in "/model mistral".chars() {
        ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_key_after(1, KeyCode::Down, KeyModifiers::NONE);
    ducky.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    assert!(ducky.text().contains("first answer"), "{}", ducky.text());
    assert!(ducky.composer().is_empty());
    ducky.type_text("second prompt").await;
    ducky.press(KeyCode::Enter).await;
    assert!(ducky.text().contains("second answer"), "{}", ducky.text());
    assert_eq!(claude.prompts().len(), 1);
    assert_eq!(mistral.models(), vec![Some("devstral-small".into())]);
}

#[tokio::test]
async fn f3_reaches_sessions_during_a_turn_and_escape_keeps_it_running() {
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "completed", SLOW);
    let mut ducky = fixture.harness_sized(140, 40);
    ducky.type_text("first request").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("second request").await;
    for character in "/model".chars() {
        ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_key_after(1, KeyCode::F(3), KeyModifiers::NONE);
    ducky.queue_key_after(2, KeyCode::Esc, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    assert!(
        ducky
            .frames()
            .iter()
            .any(|frame| frame.contains("←/→ choose") && frame.contains("/model")),
        "sessions never received focus during the turn"
    );
    assert_eq!(provider.prompts().len(), 2);
    assert!(ducky.text().contains("completed"));
    assert_eq!(ducky.composer(), "/model");
}

#[tokio::test]
async fn down_from_a_multiline_draft_reaches_sessions_during_a_turn() {
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "completed", SLOW);
    let mut ducky = fixture.harness_sized(140, 40);
    ducky.type_text("first request").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("second request").await;
    for character in "draft".chars() {
        ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_key_after(1, KeyCode::Enter, KeyModifiers::ALT);
    for character in "second line".chars() {
        ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_key_after(1, KeyCode::Up, KeyModifiers::NONE);
    ducky.queue_key_after(1, KeyCode::Down, KeyModifiers::NONE);
    ducky.queue_key_after(2, KeyCode::Down, KeyModifiers::NONE);
    ducky.queue_key_after(3, KeyCode::Up, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    assert!(
        ducky
            .frames()
            .iter()
            .any(|frame| frame.contains("←/→ choose")),
        "last-line Down did not focus sessions during the turn"
    );
    assert_eq!(provider.prompts().len(), 2);
    assert_eq!(ducky.composer(), "draft\nsecond line");
    assert!(ducky.text().contains("completed"));
}

#[tokio::test]
async fn keyboard_takeover_opens_the_active_native_session_before_its_answer() {
    use ducky_cli::agent::event::RunEvent;
    for action in ["shortcut", "strip", "/session", "/enter claude"] {
        let (fixture, provider) = Fixture::new().answering_slowly(
            ProviderId::Claude,
            "late answer must not arrive",
            SLOW,
        );
        provider.narrate([RunEvent::Started {
            session_id: Some("active-native-session".into()),
            model: None,
        }]);
        let mut ducky = fixture.harness_sized(140, 40);
        ducky.type_text("working request").await;
        if action == "shortcut" {
            ducky.queue_key_after(1, KeyCode::Char('o'), KeyModifiers::CONTROL);
        } else if action == "strip" {
            for character in "draft preserved".chars() {
                ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
            }
            ducky.queue_key_after(1, KeyCode::F(3), KeyModifiers::NONE);
            ducky.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
        } else {
            for character in action.chars() {
                ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
            }
            ducky.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
        }
        ducky.press(KeyCode::Enter).await;
        assert_eq!(
            ducky.native_handoffs(),
            &[(ProviderId::Claude, "active-native-session".to_owned())]
        );
        assert!(!ducky.text().contains("late answer must not arrive"));
        assert_eq!(provider.prompts().len(), 1);
        let saved = fixture
            .store()
            .recent_conversations(None, 1)
            .unwrap()
            .pop()
            .expect("interrupted session saved");
        let saved = fixture.store().load_conversation(&saved.id).unwrap();
        assert_eq!(
            saved.native_session(ProviderId::Claude),
            Some("active-native-session")
        );
        if action == "strip" {
            assert_eq!(ducky.composer(), "draft preserved");
        }
    }
}

#[tokio::test]
async fn trying_a_native_takeover_before_the_session_id_arrives_keeps_work_running() {
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "answer arrived normally", SLOW);
    let mut ducky = fixture.harness_sized(140, 40);
    ducky.type_text("working request").await;
    ducky.queue_key_after(1, KeyCode::F(3), KeyModifiers::NONE);
    ducky.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
    ducky.queue_key_after(2, KeyCode::Char('o'), KeyModifiers::CONTROL);
    ducky.press(KeyCode::Enter).await;
    assert!(ducky.native_handoffs().is_empty());
    assert!(
        ducky
            .frames()
            .iter()
            .any(|frame| frame.contains("Provider session starting"))
    );
    assert!(ducky.text().contains("answer arrived normally"));
    assert_eq!(provider.prompts().len(), 1);
}

#[tokio::test]
async fn session_arrows_choose_an_older_provider_while_another_is_running() {
    use ducky_cli::agent::event::RunEvent;
    let (fixture, claude) = Fixture::new().answering(ProviderId::Claude, "first answer");
    claude.narrate([RunEvent::Started {
        session_id: Some("claude-session".into()),
        model: None,
    }]);
    let (fixture, codex) = fixture.answering_slowly(ProviderId::Codex, "late codex answer", SLOW);
    codex.narrate([RunEvent::Started {
        session_id: Some("codex-session".into()),
        model: None,
    }]);
    let mut ducky = fixture.harness_sized(140, 40);
    ducky.type_text("/use claude").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("first request").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("/use codex").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("second request").await;
    ducky.queue_key_after(1, KeyCode::F(3), KeyModifiers::NONE);
    ducky.queue_key_after(1, KeyCode::Left, KeyModifiers::NONE);
    ducky.queue_key_after(1, KeyCode::Right, KeyModifiers::NONE);
    ducky.queue_key_after(1, KeyCode::Left, KeyModifiers::NONE);
    ducky.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
    ducky.press(KeyCode::Enter).await;
    assert_eq!(
        ducky.native_handoffs(),
        &[(ProviderId::Claude, "claude-session".to_owned())]
    );
    assert!(!ducky.text().contains("late codex answer"));
    assert_eq!(codex.prompts().len(), 1);
}

fn seed_two_provider_history(fixture: &Fixture) {
    use ducky_cli::{
        agent::tree::AgentRun,
        session::{Conversation, Turn},
    };
    let mut conversation = Conversation::new(fixture.working_directory().to_path_buf());
    conversation.name = Some("Previous provider exchanges".into());
    for (provider, native_id) in [
        (ProviderId::Claude, "old-claude"),
        (ProviderId::Codex, "old-codex"),
    ] {
        let mut run = AgentRun::restored(provider, format!("previous {provider} answer"));
        run.session_id = Some(native_id.into());
        conversation.record(Turn::new(format!("previous {provider} request"), vec![run]));
    }
    fixture.store().save_conversation(&conversation).unwrap();
}

async fn restore_previous_provider_history(ui: &mut ducky_cli::ui::harness::Harness<'_>) {
    ui.type_text("/resume").await;
    ui.press(KeyCode::Enter).await;
    ui.wait_for_history().await;
    ui.type_text("Previous provider exchanges").await;
    ui.press(KeyCode::Enter).await;
    ui.type_text("/use claude").await;
    ui.press(KeyCode::Enter).await;
}

#[tokio::test]
async fn native_takeover_defaults_to_active_primary_after_returning_to_an_earlier_provider() {
    use ducky_cli::agent::event::RunEvent;
    for shortcut in [true, false] {
        let (fixture, provider) =
            Fixture::new().answering_slowly(ProviderId::Claude, "too late", SLOW);
        provider.narrate([RunEvent::Started {
            session_id: Some("fresh-claude".into()),
            model: None,
        }]);
        seed_two_provider_history(&fixture);
        let mut ui = fixture.harness_sized(160, 40);
        restore_previous_provider_history(&mut ui).await;
        ui.type_text("return to the first provider").await;
        if shortcut {
            ui.queue_key_after(1, KeyCode::Char('o'), KeyModifiers::CONTROL);
        } else {
            ui.queue_key_after(1, KeyCode::F(3), KeyModifiers::NONE);
            ui.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
        }
        ui.press(KeyCode::Enter).await;
        assert_eq!(
            ui.native_handoffs(),
            &[(ProviderId::Claude, "fresh-claude".to_owned())]
        );
        assert!(!ui.text().contains("too late"));
    }
}

#[tokio::test]
async fn a_new_active_run_cannot_offer_an_older_providers_native_id_before_started() {
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "new answer completed", SLOW);
    seed_two_provider_history(&fixture);
    let mut ui = fixture.harness_sized(160, 40);
    restore_previous_provider_history(&mut ui).await;
    ui.type_text("new context for claude").await;
    ui.queue_key_after(1, KeyCode::Char('o'), KeyModifiers::CONTROL);
    ui.press(KeyCode::Enter).await;
    assert!(
        ui.native_handoffs().is_empty(),
        "an old session was exposed as the current request"
    );
    assert!(
        ui.frames()
            .iter()
            .any(|frame| frame.contains("Provider session starting"))
    );
    assert!(ui.text().contains("new answer completed"));
    assert_eq!(
        provider.resumes(),
        vec![None],
        "this request was a fresh context handoff"
    );
}

#[tokio::test]
async fn native_takeover_during_review_opens_the_primary_conversation() {
    use ducky_cli::agent::event::RunEvent;
    let (fixture, primary) = Fixture::new().answering(ProviderId::Claude, "primary work completed");
    primary.narrate([RunEvent::Started {
        session_id: Some("primary-native".into()),
        model: None,
    }]);
    let (fixture, reviewer) =
        fixture.answering_slowly(ProviderId::Codex, "review should be interrupted", SLOW);
    reviewer.narrate([RunEvent::Started {
        session_id: Some("review-native".into()),
        model: None,
    }]);
    let mut ui = fixture.harness_sized(160, 40);
    for command in ["/use claude", "/review"] {
        ui.type_text(command).await;
        ui.press(KeyCode::Enter).await;
    }
    ui.type_text("review this task").await;
    ui.queue_key_after(1, KeyCode::Char('o'), KeyModifiers::CONTROL);
    ui.press(KeyCode::Enter).await;
    assert_eq!(
        reviewer.prompts().len(),
        1,
        "the takeover must occur during review"
    );
    assert_eq!(
        ui.native_handoffs(),
        &[(ProviderId::Claude, "primary-native".to_owned())]
    );
    assert!(ui.text().contains("primary work completed"));
    assert!(!ui.text().contains("review should be interrupted"));
}

#[tokio::test]
async fn narrow_session_strip_keeps_the_live_takeover_key_visible() {
    use ducky_cli::agent::event::RunEvent;
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "completed", SLOW);
    provider.narrate([RunEvent::Started {
        session_id: Some("live-session".into()),
        model: None,
    }]);
    let mut ui = fixture.harness_sized(80, 24);
    ui.type_text("a long prompt whose title would otherwise push the action off the screen")
        .await;
    ui.queue_key_after(1, KeyCode::F(3), KeyModifiers::NONE);
    ui.press(KeyCode::Enter).await;
    assert!(
        ui.frames().iter().any(|frame| frame.lines().any(|line| {
            line.contains("running")
                && line.contains("Enter takes over")
                && line.contains("Ctrl-B returns")
        })),
        "the native action must be visible at 80 columns"
    );
    assert!(ui.text().contains("completed"));
}
