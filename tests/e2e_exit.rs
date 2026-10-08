//! Leaving Ducky, and the keys that must not do it by accident.
//!
//! Ctrl+C is the key a user presses out of habit from every other terminal
//! program, where it means "stop". In Ducky it clears the draft — so the risk is
//! the opposite one: a user who genuinely wants out finds that nothing they
//! reach for works. These pin both halves.

use crossterm::event::{KeyCode, KeyModifiers};
use ducky_cli::ui::harness::Fixture;

const CONTROL: KeyModifiers = KeyModifiers::CONTROL;

#[tokio::test]
async fn one_ctrl_c_clears_the_draft_without_leaving() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();
    ducky.type_text("a prompt I no longer want").await;

    ducky.press_with(KeyCode::Char('c'), CONTROL).await;

    assert!(
        ducky.composer().is_empty(),
        "Ctrl+C threw the draft away, which is what it is for"
    );
    assert!(
        !ducky.quit_requested(),
        "one Ctrl+C must never end the session"
    );
}

#[tokio::test]
async fn the_first_ctrl_c_says_what_a_second_one_would_do() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();

    ducky.press_with(KeyCode::Char('c'), CONTROL).await;

    let screen = ducky.text();
    assert!(
        screen.contains("Ctrl+C again"),
        "an exit the user cannot discover is not an exit: {screen}"
    );
}

#[tokio::test]
async fn two_ctrl_cs_in_a_row_leave() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();

    ducky.press_with(KeyCode::Char('c'), CONTROL).await;
    assert!(!ducky.quit_requested(), "still here after the first");

    ducky.press_with(KeyCode::Char('c'), CONTROL).await;
    assert!(ducky.quit_requested(), "the second press left");
}

/// Ctrl+D is the documented way out, and it outranks every modal on purpose:
/// a dialog must never be able to trap the user.
#[tokio::test]
async fn ctrl_d_leaves_from_an_empty_composer() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();

    ducky.press_with(KeyCode::Char('d'), CONTROL).await;

    assert!(ducky.quit_requested(), "Ctrl+D is the way out");
}

/// Typing between the two presses is a user who carried on working, not a user
/// answering the hint. The second Ctrl+C then clears what they typed rather
/// than ending the session under them.
#[tokio::test]
async fn a_ctrl_c_that_was_answered_by_typing_is_not_half_an_exit() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();

    ducky.press_with(KeyCode::Char('c'), CONTROL).await;
    ducky.type_text("actually, one more thing").await;
    ducky.press_with(KeyCode::Char('c'), CONTROL).await;

    assert!(
        ducky.composer().is_empty(),
        "the second Ctrl+C cleared the new draft"
    );
    assert!(
        !ducky.quit_requested(),
        "a Ctrl+C the user typed over is not the first half of an exit"
    );
}
