//! Slash commands, typed the way a user types them.
//!
//! `ui/command.rs` already proves the parser and the fuzzy match in isolation.
//! What it cannot prove is that typing `/help` and pressing Enter puts help on
//! the screen — that path runs through the composer, the palette, `submit` and
//! `command`, and every one of them can swallow it.

use crossterm::event::KeyCode;
use ducky_cli::ui::harness::Fixture;

/// Type a command and send it.
async fn run(ducky: &mut ducky_cli::ui::harness::Harness<'_>, command: &str) {
    ducky.type_text(command).await;
    ducky.press(KeyCode::Enter).await;
}

#[tokio::test]
async fn slash_help_puts_the_keys_on_screen() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    run(&mut ducky, "/help").await;

    let screen = ducky.text();
    assert!(
        screen.contains("Ctrl+C"),
        "help lists the keys, and Ctrl+C is one of them: {screen}"
    );
}

#[tokio::test]
async fn typing_a_slash_opens_the_command_palette() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("/").await;

    let screen = ducky.text();
    assert!(
        screen.contains("commands"),
        "the palette opens as soon as the slash is typed: {screen}"
    );
    assert!(
        screen.contains("/status"),
        "and it is already listing commands to choose from: {screen}"
    );
}

#[tokio::test]
async fn an_unknown_command_says_so_rather_than_being_sent_to_a_provider() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    run(&mut ducky, "/definitelynotacommand").await;

    let screen = ducky.text();
    assert!(
        !screen.contains("routing request"),
        "an unknown command must never reach a provider: {screen}"
    );
}

#[tokio::test]
async fn slash_quit_asks_the_interface_to_exit() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    run(&mut ducky, "/quit").await;

    assert!(ducky.quit_requested(), "/quit exits");
}

/// `/exit` is a spelling of `/quit`, not a feature of its own — but a spelling
/// that stopped working would be just as broken.
#[tokio::test]
async fn slash_exit_is_a_spelling_of_quit() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    run(&mut ducky, "/exit").await;

    assert!(ducky.quit_requested(), "/exit exits");
}

/// Enter on a highlighted completion completes it; it does not also send it.
///
/// So `/q` — which is a real alias the parser accepts — takes two Enters from
/// the keyboard: one to become `/quit`, one to run. Worth pinning because it is
/// the difference between "the alias is broken" and "the palette answered
/// first", and those look identical from outside.
#[tokio::test]
async fn a_prefix_completes_before_it_sends() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("/q").await;
    ducky.press(KeyCode::Enter).await;

    assert_eq!(
        ducky.composer(),
        "/quit",
        "the first Enter took the highlighted completion"
    );
    assert!(
        !ducky.quit_requested(),
        "completing a command must not also run it"
    );

    ducky.press(KeyCode::Enter).await;
    assert!(ducky.quit_requested(), "the second Enter ran it");
}

#[tokio::test]
async fn timestamps_can_be_turned_on_and_off_again() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.seed_prompts(["a message with a time"]);

    let without = ducky.text();
    run(&mut ducky, "/timestamps").await;
    let with = ducky.text();
    assert_ne!(
        without, with,
        "turning timestamps on changed what the transcript shows"
    );

    run(&mut ducky, "/timestamps").await;
    assert_eq!(
        without,
        ducky.text(),
        "turning them off again put the transcript back exactly as it was"
    );
}

/// A command is not a prompt: it must never reach the transcript as one.
#[tokio::test]
async fn a_command_does_not_become_a_message_in_the_history() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    run(&mut ducky, "/help").await;
    ducky.press(KeyCode::Up).await;

    assert!(
        ducky.composer().is_empty(),
        "the history walk found a command to recall, and commands are not prompts: {:?}",
        ducky.composer()
    );
}

#[tokio::test]
async fn exact_model_command_shows_models_without_a_trailing_space() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("/model").await;
    let screen = ducky.text();
    assert!(screen.contains("/model claude/sonnet"), "{screen}");
    assert!(screen.contains("/model auto"), "{screen}");
}

#[tokio::test]
async fn enter_applies_the_highlighted_mistral_model_before_the_next_prompt() {
    use ducky_cli::ProviderId;
    let (fixture, claude) = Fixture::new()
        .with_directory_trust(ducky_cli::trust::Trust::Trusted)
        .answering(ProviderId::Claude, "wrong provider");
    let (fixture, mistral) = fixture.answering(ProviderId::Mistral, "Mistral answered");
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("/model mistral").await;
    ducky.press(KeyCode::Down).await;
    ducky.press(KeyCode::Enter).await;
    assert!(ducky.composer().is_empty());
    let screen = ducky.text();
    assert!(screen.contains("Devstral Small"), "{screen}");
    ducky.type_text("Coucou").await;
    ducky.press(KeyCode::Enter).await;
    assert!(
        ducky.text().contains("Mistral answered"),
        "{}",
        ducky.text()
    );
    assert!(claude.prompts().is_empty());
    assert_eq!(mistral.models(), vec![Some("devstral-small".into())]);
}

#[tokio::test]
async fn tab_keeps_a_model_choice_editable_until_enter() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("/model mistral").await;
    ducky.press(KeyCode::Down).await;
    ducky.press(KeyCode::Tab).await;
    assert_eq!(ducky.composer(), "/model mistral/devstral-small");
    ducky.press(KeyCode::Enter).await;
    assert!(ducky.composer().is_empty());
    assert!(ducky.text().contains("Devstral Small"), "{}", ducky.text());
}

#[tokio::test]
async fn a_custom_qualified_model_is_never_replaced_by_a_fuzzy_catalog_match() {
    use ducky_cli::ProviderId;
    let (fixture, mistral) = Fixture::new()
        .with_directory_trust(ducky_cli::trust::Trust::Trusted)
        .answering(ProviderId::Mistral, "custom model answered");
    let mut ducky = fixture.harness_sized(100, 40);
    run(&mut ducky, "/model mistral/dev").await;
    run(&mut ducky, "Coucou").await;
    assert!(
        ducky.text().contains("custom model answered"),
        "{}",
        ducky.text()
    );
    assert_eq!(mistral.models(), vec![Some("dev".into())]);
}
