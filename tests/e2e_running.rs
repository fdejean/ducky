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
