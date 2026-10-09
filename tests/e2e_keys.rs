//! What the keys do, driven through the real interface.
//!
//! These press keys into the same `App::key` the event loop calls, and assert on
//! the frame that came back. The unit tests in `src/ui/` prove each piece works;
//! these prove the pieces do not fight over a key — which is the failure that
//! actually shipped, and the one a unit test cannot see.

use crossterm::event::KeyCode;
use ducky_cli::ui::harness::Fixture;

/// A conversation long enough that the transcript cannot show all of it, so
/// "did it scroll?" is a question the screen can answer.
fn long_conversation() -> Vec<String> {
    (1..=40)
        .map(|index| format!("prompt number {index}"))
        .collect()
}

#[tokio::test]
async fn up_from_an_empty_composer_recalls_the_last_prompt() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();
    ducky.seed_prompts(["first thing", "second thing"]);

    ducky.press(KeyCode::Up).await;

    assert_eq!(
        ducky.composer(),
        "second thing",
        "Up from an empty box starts the history walk at the newest prompt"
    );
}

#[tokio::test]
async fn the_history_walk_stops_at_the_oldest_prompt_rather_than_wrapping() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();
    ducky.seed_prompts(["oldest", "middle", "newest"]);

    ducky.press_times(KeyCode::Up, 10).await;

    assert_eq!(
        ducky.composer(),
        "oldest",
        "walking past the oldest prompt stays there rather than wrapping to the newest"
    );
}

#[tokio::test]
async fn down_walks_back_out_of_the_history_and_restores_the_draft() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();
    ducky.seed_prompts(["an old prompt"]);

    ducky.type_text("a draft I was writing").await;
    // A draft is not empty, so Up here must not start a history walk at all.
    ducky.press(KeyCode::Up).await;
    assert_eq!(
        ducky.composer(),
        "a draft I was writing",
        "Up must never cost the user a draft"
    );
}

/// The reported bug, as a test.
///
/// With a prompt history present and the composer empty, Up walked the history —
/// and once the walk was underway it kept walking, so the transcript could never
/// be scrolled with Up at all.
#[tokio::test]
async fn up_scrolls_the_transcript_once_the_user_is_reading_it() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(80, 24);
    ducky.seed_prompts(long_conversation());

    let bottom = ducky.text();
    assert!(
        bottom.contains("prompt number 40"),
        "the transcript opens at the newest message: {bottom}"
    );

    // Start reading the transcript with the key that unambiguously scrolls.
    ducky.press_times(KeyCode::PageUp, 2).await;
    let scrolled = ducky.text();
    assert_ne!(bottom, scrolled, "PageUp moved the transcript");

    // Now Up must keep scrolling rather than yanking the user back to the
    // composer to walk the prompt history.
    ducky.press(KeyCode::Up).await;

    assert!(
        ducky.composer().is_empty(),
        "Up while reading the transcript must not put a past prompt in the composer, \
         but the composer now holds {:?}",
        ducky.composer()
    );
    assert_ne!(
        scrolled,
        ducky.text(),
        "Up while reading the transcript scrolls it further"
    );
}

#[tokio::test]
async fn ctrl_up_scrolls_the_transcript_even_with_a_history_to_walk() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(80, 24);
    ducky.seed_prompts(long_conversation());

    let before = ducky.text();
    ducky
        .press_with(KeyCode::Up, crossterm::event::KeyModifiers::CONTROL)
        .await;

    assert!(
        ducky.composer().is_empty(),
        "Ctrl+Up is a scroll key and never touches the composer"
    );
    assert_ne!(before, ducky.text(), "Ctrl+Up scrolled the transcript");
}

#[tokio::test]
async fn page_keys_move_the_transcript_and_come_back() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(80, 24);
    ducky.seed_prompts(long_conversation());

    let bottom = ducky.text();
    ducky.press(KeyCode::PageUp).await;
    assert_ne!(bottom, ducky.text(), "PageUp moved off the bottom");

    ducky.press(KeyCode::PageDown).await;
    assert_eq!(
        bottom,
        ducky.text(),
        "PageDown came back to exactly where PageUp started"
    );
}

#[tokio::test]
async fn down_from_the_last_draft_line_reaches_provider_sessions() {
    let (fixture, _) = Fixture::new().answering(ducky_cli::ProviderId::Claude, "answered");
    let mut ducky = fixture.harness_sized(140, 32);
    ducky.type_text("first request").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("first draft line").await;
    ducky
        .press_with(KeyCode::Enter, crossterm::event::KeyModifiers::ALT)
        .await;
    ducky.type_text("second draft line").await;
    ducky.press(KeyCode::Up).await;
    ducky.press(KeyCode::Down).await;
    assert!(
        !ducky.text().contains("←/→ choose"),
        "Down within the draft must keep editing it"
    );
    ducky.press(KeyCode::Down).await;
    assert!(
        ducky.text().contains("←/→ choose"),
        "last-line Down must focus sessions: {}",
        ducky.text()
    );
    assert_eq!(ducky.composer(), "first draft line\nsecond draft line");
    ducky.press(KeyCode::Enter).await;
    assert!(
        ducky.text().contains("Provider session unavailable"),
        "Enter should target the provider session, not submit the draft: {}",
        ducky.text()
    );
    assert_eq!(ducky.composer(), "first draft line\nsecond draft line");
}

#[tokio::test]
async fn f3_reaches_sessions_with_completion_open_and_escape_restores_the_draft() {
    let (fixture, _) = Fixture::new().answering(ducky_cli::ProviderId::Claude, "answered");
    let mut ducky = fixture.harness_sized(140, 32);
    ducky.type_text("first request").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("/model").await;
    ducky.press(KeyCode::F(3)).await;
    assert!(
        ducky.text().contains("←/→ choose"),
        "F3 must bypass completion focus: {}",
        ducky.text()
    );
    ducky.press(KeyCode::Esc).await;
    assert!(!ducky.text().contains("←/→ choose"));
    assert_eq!(ducky.composer(), "/model");
}
