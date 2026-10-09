//! Who owns the keyboard.
//!
//! Several surfaces claim every key while they are on screen — the panel, the
//! command palette, the diff viewer, the dialogs, the queued strip. Each is
//! correct alone. The failure is the seam: a key that reaches two of them, or
//! none, or the composer underneath. That is invisible to a unit test of either
//! side, and it is what these press.

use crossterm::event::{KeyCode, KeyModifiers};
use ducky_cli::ui::harness::Fixture;

const CONTROL: KeyModifiers = KeyModifiers::CONTROL;

#[tokio::test]
async fn the_panel_opens_and_esc_closes_it() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);
    let closed = ducky.text();

    ducky.type_text("/status").await;
    ducky.press(KeyCode::Enter).await;
    let open = ducky.text();
    assert_ne!(closed, open, "/status opened the panel");

    ducky.press(KeyCode::Esc).await;
    assert_eq!(
        closed,
        ducky.text(),
        "Esc closed the panel and put the screen back as it was"
    );
}

/// The panel is modal: while it is up, the characters that would otherwise be
/// typed into the composer belong to it.
#[tokio::test]
async fn typing_while_the_panel_is_open_does_not_reach_the_composer() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("/status").await;
    ducky.press(KeyCode::Enter).await;
    ducky.type_text("hello").await;

    assert!(
        ducky.composer().is_empty(),
        "the panel owned those keys, but the composer holds {:?}",
        ducky.composer()
    );
}

#[tokio::test]
async fn ctrl_p_browses_every_command_from_an_empty_composer() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.press_with(KeyCode::Char('p'), CONTROL).await;

    let screen = ducky.text();
    assert!(
        screen.contains("commands"),
        "Ctrl+P opened the palette: {screen}"
    );
}

#[tokio::test]
async fn esc_closes_the_command_palette_without_sending_anything() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.press_with(KeyCode::Char('p'), CONTROL).await;
    ducky.press(KeyCode::Esc).await;

    let screen = ducky.text();
    assert!(
        !screen.contains("routing request"),
        "closing the palette must not send anything: {screen}"
    );
}

#[tokio::test]
async fn f1_shows_the_keys() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.press(KeyCode::F(1)).await;

    let screen = ducky.text();
    assert!(
        screen.contains("Ctrl+C"),
        "F1 lists the keys, and Ctrl+C is one of them: {screen}"
    );
}

/// Shift+Tab cycles how much a turn may do without asking. The mode has to
/// actually change on screen: an earlier bug spent the key moving a highlight
/// and left the mode alone, which read as the key being ignored.
#[tokio::test]
async fn shift_tab_cycles_the_approval_mode_visibly() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    let before = ducky.text();
    ducky.press(KeyCode::BackTab).await;

    assert_ne!(
        before,
        ducky.text(),
        "Shift+Tab changed the approval mode, and said so"
    );
}

#[tokio::test]
async fn f2_cycles_the_effort() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);
    assert!(
        ducky.text().contains("effort Balanced"),
        "the interface opens on the middle tier"
    );

    ducky.press(KeyCode::F(2)).await;

    assert!(
        ducky.text().contains("effort Fast"),
        "F2 moved to Fast: {}",
        ducky.text()
    );
}

/// A draft survives everything that is not aimed at it. Opening a panel, reading
/// it and closing it must give the composer back untouched.
#[tokio::test]
async fn a_draft_survives_a_trip_through_the_panel() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    ducky.type_text("half a thought").await;
    ducky.press_with(KeyCode::Char('p'), CONTROL).await;
    ducky.press(KeyCode::Esc).await;

    assert_eq!(
        ducky.composer(),
        "half a thought",
        "the draft came back exactly as it was left"
    );
}

#[tokio::test]
async fn escape_hides_suggestions_and_editing_opens_them_again() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.press_with(KeyCode::Char('p'), CONTROL).await;
    assert!(ducky.text().contains("/status"));
    ducky.press(KeyCode::Esc).await;
    assert!(!ducky.text().contains("/status"), "{}", ducky.text());
    assert_eq!(ducky.composer(), "/");
    ducky.type_text("sta").await;
    assert!(ducky.text().contains("/status"), "{}", ducky.text());
    ducky.press(KeyCode::Esc).await;
    ducky.press_with(KeyCode::Char('p'), CONTROL).await;
    assert!(
        ducky.text().contains("/status"),
        "Ctrl+P reopens the same draft"
    );
}
