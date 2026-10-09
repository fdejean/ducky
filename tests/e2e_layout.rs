//! The same keyboard and surfaces must survive terminals smaller than their content.

use crossterm::event::KeyCode;
use ducky_cli::ui::harness::Fixture;

#[tokio::test]
async fn a_full_transcript_has_breathing_room_above_the_composer() {
    let answer = (1..=60)
        .map(|line| format!("answer line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    for (width, height, has_gap) in [
        (80, 24, true),
        (120, 40, true),
        (20, 7, true),
        (20, 6, false),
    ] {
        let (fixture, _) = Fixture::new().answering(ducky_cli::ProviderId::Claude, &answer);
        let mut ducky = fixture.harness_sized(width, height);
        ducky.type_text("fill the transcript").await;
        ducky.press(KeyCode::Enter).await;
        let screen = ducky.text();
        let lines = screen.lines().collect::<Vec<_>>();
        let composer_top = lines.iter().position(|line| line.starts_with('╭')).unwrap();
        assert_eq!(
            lines[composer_top - 1].trim().is_empty(),
            has_gap,
            "{width}x{height}: {screen}"
        );
        assert!(
            screen.contains("answer line 60"),
            "the answer's end stays visible: {screen}"
        );
        ducky.press_times(KeyCode::PageUp, 10).await;
        assert!(
            !ducky.text().contains("answer line 60"),
            "scrolling still reaches earlier text"
        );
    }
}

#[tokio::test]
async fn tiny_terminals_keep_panel_keyboard_ownership_and_can_be_left() {
    for (width, height) in [(1, 1), (20, 5), (80, 24)] {
        let fixture = Fixture::new();
        let mut ducky = fixture.harness_sized(width, height);
        ducky.draw();
        for command in ["/status", "/stats", "/usage", "/agents", "/config"] {
            ducky.type_text(command).await;
            ducky.press(KeyCode::Enter).await;
            ducky.type_text("unintended input").await;
            assert_eq!(
                ducky.composer(),
                "",
                "panel leaked keys at {width}x{height}"
            );
            ducky.press(KeyCode::Esc).await;
        }
        ducky.type_text("/help").await;
        ducky.press(KeyCode::Enter).await;
        ducky.press(KeyCode::PageUp).await;
        ducky.press(KeyCode::PageDown).await;
        ducky.type_text("a draft").await;
        assert_eq!(ducky.composer(), "a draft");
        ducky
            .press_with(KeyCode::Char('d'), crossterm::event::KeyModifiers::CONTROL)
            .await;
        assert!(ducky.quit_requested());
    }
}
