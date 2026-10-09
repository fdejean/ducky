//! Completion clicks resolve the actual painted row in both event readers.

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ducky_cli::{ProviderId, ui::harness::Fixture};
use std::time::Duration;

fn cell(frame: &str, value: &str) -> (u16, u16) {
    frame
        .lines()
        .enumerate()
        .find_map(|(row, line)| {
            let byte = line.find(value)?;
            Some((line[..byte].chars().count() as u16, row as u16))
        })
        .unwrap_or_else(|| panic!("missing {value:?} in frame: {frame}"))
}

#[tokio::test]
async fn clicking_a_model_applies_it_and_the_next_request_uses_it() {
    let (fixture, claude) = Fixture::new().answering(ProviderId::Claude, "done");
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("/model sonnet").await;
    let (x, y) = cell(&ducky.text(), "/model claude/sonnet");
    ducky.click(x, y).await;
    assert!(ducky.composer().is_empty());
    assert!(ducky.text().contains("Claude Sonnet"), "{}", ducky.text());
    ducky.type_text("answer this").await;
    ducky.press(KeyCode::Enter).await;
    assert_eq!(claude.models(), vec![Some("sonnet".into())]);
}

#[tokio::test]
async fn clicking_a_scrolled_popup_uses_its_visible_offset() {
    let (fixture, claude) = Fixture::new().answering(ProviderId::Claude, "done");
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("/model").await;
    ducky.press_times(KeyCode::Down, 7).await;
    let frame = ducky.text();
    let visible = frame
        .lines()
        .find_map(|line| {
            let start = line.find("/model claude/")?;
            Some(
                line[start..]
                    .split_whitespace()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        })
        .unwrap_or_else(|| panic!("expected a visible Claude row after scrolling: {frame}"));
    let (x, y) = cell(&frame, &visible);
    ducky.click(x, y).await;
    assert!(ducky.composer().is_empty());
    ducky.type_text("answer this").await;
    ducky.press(KeyCode::Enter).await;
    let model = visible.strip_prefix("/model claude/").unwrap();
    assert_eq!(claude.models(), vec![Some(model.into())]);
}

#[tokio::test]
async fn command_clicks_fill_the_draft_and_popup_borders_do_nothing() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("/qui").await;
    let (x, y) = cell(&ducky.text(), "/quit");
    ducky.click(0, y).await;
    assert_eq!(ducky.composer(), "/qui");
    ducky.click(x, y).await;
    assert_eq!(ducky.composer(), "/quit");
    assert!(
        !ducky.quit_requested(),
        "a completion click must not execute /quit"
    );
}

#[tokio::test]
async fn popup_wheel_navigation_and_transcript_wheel_have_separate_owners() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 30);
    ducky.seed_prompts((0..60).map(|n| format!("older message {n:02}")));
    ducky.type_text("/model").await;
    let (x, y) = cell(&ducky.text(), "/model auto");
    ducky.mouse(MouseEventKind::ScrollDown, x, y).await;
    assert!(
        ducky
            .text()
            .lines()
            .any(|line| line.contains('›') && line.contains("claude/opus")),
        "{}",
        ducky.text()
    );
    ducky.press(KeyCode::Esc).await;
    let bottom = ducky.text();
    ducky.mouse(MouseEventKind::ScrollUp, 10, 2).await;
    assert_ne!(ducky.text(), bottom);
    assert!(ducky.text().contains("older message"));
}

#[tokio::test]
async fn clicking_a_model_during_a_turn_changes_the_next_request_immediately() {
    let (fixture, claude) =
        Fixture::new().answering_slowly(ProviderId::Claude, "done", Duration::from_millis(450));
    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("/model sonnet").await;
    let (x, y) = cell(&ducky.text(), "/model claude/sonnet");
    ducky
        .press_with(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .await;
    ducky.type_text("first request").await;
    for character in "/model sonnet".chars() {
        ducky.queue_key_after(1, KeyCode::Char(character), KeyModifiers::NONE);
    }
    ducky.queue_mouse_after(2, MouseEventKind::Down(MouseButton::Left), x, y);
    ducky.press(KeyCode::Enter).await;
    assert!(ducky.composer().is_empty());
    assert!(
        ducky
            .frames()
            .iter()
            .any(|frame| frame.contains("Enter queues")
                && !frame.contains("/model sonnet")
                && !frame.contains("/model claude/sonnet")),
        "the setting was not visible during the turn"
    );
    ducky.type_text("second request").await;
    ducky.press(KeyCode::Enter).await;
    assert_eq!(claude.models().last(), Some(&Some("sonnet".into())));
    assert_eq!(
        claude.prompts().len(),
        2,
        "the click must never queue a prompt"
    );
}
