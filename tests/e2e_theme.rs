//! Theme surfaces must cover terminal defaults, including after overlays clear.

use crossterm::event::KeyCode;
use ducky_cli::{
    config::Config,
    ui::{
        harness::Fixture,
        theme::{Appearance, theme},
    },
};
use ratatui::style::Color;

#[tokio::test]
async fn every_surface_paints_its_background_and_body_text() {
    for appearance in Appearance::ALL {
        let mut config = Config::default();
        config.interface.appearance = appearance;
        let fixture = Fixture::with_config(config);
        for (width, height) in [(80, 24), (100, 32)] {
            let mut ducky = fixture.harness_sized(width, height);
            ducky.draw();
            let palette = theme();
            assert_eq!(ducky.screen().buffer()[(0, 0)].bg, palette.background);
            assert!(
                ducky
                    .screen()
                    .buffer()
                    .content
                    .iter()
                    .all(|cell| cell.bg != Color::Reset)
            );
            ducky.type_text("/").await;
            assert!(ducky.text().contains("commands"));
            assert!(
                ducky
                    .screen()
                    .buffer()
                    .content
                    .iter()
                    .all(|cell| cell.bg != Color::Reset)
            );
            ducky.press(KeyCode::Esc).await;
            ducky
                .press_with(KeyCode::Char('u'), crossterm::event::KeyModifiers::CONTROL)
                .await;
            ducky.type_text("/status").await;
            ducky.press(KeyCode::Enter).await;
            let frame = ducky.screen().buffer();
            assert!(
                frame
                    .content
                    .iter()
                    .any(|cell| cell.bg == palette.background_panel)
            );
            assert!(frame.content.iter().all(|cell| cell.bg != Color::Reset));
        }
    }
}
