//! The same keyboard and surfaces must survive terminals smaller than their content.

use crossterm::event::KeyCode;
use ducky_cli::ui::harness::Fixture;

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
