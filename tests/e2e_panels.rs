//! What the panels show, with something real to show.
//!
//! `/status`, `/stats`, `/usage` and `/config` all open the same panel on
//! different tabs. `e2e_modals.rs` proves the panel opens, closes and owns the
//! keyboard; these prove it is not empty — that a figure written to the store
//! reaches the screen, and that moving between tabs shows different things.
//!
//! A panel reads its figures when the interface is built, so everything here
//! seeds the store *before* asking for a harness.

use crossterm::event::KeyCode;
use ducky_cli::ProviderId;
use ducky_cli::store::SessionStatus;
use ducky_cli::ui::harness::{Fixture, Harness};

async fn open(ducky: &mut Harness<'_>, command: &str) {
    ducky.type_text(command).await;
    ducky.press(KeyCode::Enter).await;
}

/// Sessions in three different states, so a count that is wired to the wrong
/// one shows up as the wrong number rather than as no number.
fn seed_sessions(fixture: &Fixture) {
    let store = fixture.store();
    for _ in 0..3 {
        let id = store
            .create_session("a finished task", ProviderId::Claude, None)
            .expect("create a session");
        store
            .finish_session(&id, SessionStatus::Complete)
            .expect("finish it");
    }
    let id = store
        .create_session("a failed task", ProviderId::Codex, None)
        .expect("create a session");
    store
        .finish_session(&id, SessionStatus::Failed)
        .expect("fail it");
}

#[tokio::test]
async fn the_stats_panel_shows_the_sessions_that_really_happened() {
    let fixture = Fixture::new();
    seed_sessions(&fixture);
    let mut ducky = fixture.harness_sized(100, 40);

    open(&mut ducky, "/stats").await;

    let screen = ducky.text();
    assert!(
        screen.contains("Sessions: 4"),
        "four sessions were recorded and the panel counts all of them: {screen}"
    );
}

/// An empty store is the first thing a new user sees. It must read as "nothing
/// yet" rather than as a broken panel — and, just as importantly, it must not
/// read as somebody else's history.
///
/// This is the regression guard for a real one: `usage::open` finds the ledger
/// in the user's data directory, so this panel used to fold the history of
/// whoever ran the test into its own figures. It passed either way, which is
/// exactly the problem — the numbers on screen came from the developer's
/// machine.
#[tokio::test]
async fn a_fresh_interface_shows_no_history_rather_than_the_machines_own() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    open(&mut ducky, "/stats").await;

    let screen = ducky.text();
    assert!(
        screen.contains("Sessions: 0"),
        "a fresh fixture has run nothing: {screen}"
    );
    assert!(
        screen.contains("Total tokens: 0"),
        "and spent nothing — a non-zero total here is the developer's own ledger \
         leaking into the test: {screen}"
    );
    assert!(
        screen.contains("Favorite model: none recorded"),
        "with no model to have a favourite among: {screen}"
    );
}

#[tokio::test]
async fn the_stats_panel_shows_the_tokens_that_were_really_spent() {
    let fixture = Fixture::new();
    fixture.seed_usage(ProviderId::Claude, "Claude Opus 4.8", 1_000, 500);
    fixture.seed_usage(ProviderId::Codex, "GPT-5", 300, 200);
    let mut ducky = fixture.harness_sized(100, 40);

    open(&mut ducky, "/stats").await;

    let screen = ducky.text();
    assert!(
        screen.contains("Total tokens: 2.0k"),
        "1000+500+300+200 is 2000, which the panel adds up and abbreviates: {screen}"
    );
    assert!(
        screen.contains("Claude Opus 4.8"),
        "the busiest model is named: {screen}"
    );
}

#[tokio::test]
async fn each_command_opens_its_own_tab() {
    let fixture = Fixture::new();
    seed_sessions(&fixture);

    let mut seen: Vec<String> = Vec::new();
    for command in ["/status", "/stats", "/usage", "/config"] {
        let mut ducky = fixture.harness_sized(100, 40);
        open(&mut ducky, command).await;
        seen.push(ducky.text());
    }

    for (index, first) in seen.iter().enumerate() {
        for second in seen.iter().skip(index + 1) {
            assert_ne!(
                first, second,
                "each of /status, /stats, /usage and /config opens a different tab"
            );
        }
    }
}

/// Tab moves between the panel's tabs. The panel owns the key, so this also
/// proves it is not reaching the composer's completion behind it.
#[tokio::test]
async fn tab_cycles_the_panel_and_comes_back_around() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    open(&mut ducky, "/status").await;
    let first = ducky.text();

    ducky.press(KeyCode::Tab).await;
    assert_ne!(first, ducky.text(), "Tab moved to the next tab");

    // Six tabs, so five more presses return to where it started.
    ducky.press_times(KeyCode::Tab, 5).await;
    assert_eq!(
        first,
        ducky.text(),
        "cycling all the way round came back to the tab it opened on"
    );
}

#[tokio::test]
async fn a_digit_jumps_straight_to_a_tab() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);

    open(&mut ducky, "/status").await;
    let first = ducky.text();

    ducky.press(KeyCode::Char('2')).await;
    let second = ducky.text();
    assert_ne!(first, second, "2 jumped to the second tab");

    ducky.press(KeyCode::Char('1')).await;
    assert_eq!(first, ducky.text(), "1 came back to the first");
}

/// `q` closes the panel, the same as Esc. It is a reading surface, and `q` is
/// what a pager quits with.
#[tokio::test]
async fn q_closes_the_panel_without_typing_a_q() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness_sized(100, 40);
    let closed = ducky.text();

    open(&mut ducky, "/status").await;
    ducky.press(KeyCode::Char('q')).await;

    assert_eq!(closed, ducky.text(), "q closed the panel");
    assert!(
        ducky.composer().is_empty(),
        "and the q went to the panel, not into the composer: {:?}",
        ducky.composer()
    );
}

#[tokio::test]
async fn a_turn_without_quota_events_keeps_the_last_provider_account_snapshot() {
    use ducky_cli::usage::quota::{ProviderMetadata, QuotaSource, QuotaWindow};
    let (fixture, _) = Fixture::new().answering(ProviderId::Claude, "completed answer");
    let fixture = fixture.with_quota(
        ProviderId::Claude,
        ProviderMetadata {
            model: None,
            quota_windows: vec![QuotaWindow {
                label: "five hour".into(),
                used_percent: Some(25.0),
                window_minutes: Some(300),
                resets_at: None,
                source: QuotaSource::ProviderReported,
            }],
        },
    );
    let mut ducky = fixture.harness_sized(100, 40);
    open(&mut ducky, "/usage").await;
    assert!(
        ducky.text().contains("25%"),
        "native sample missing: {}",
        ducky.text()
    );
    ducky.press(KeyCode::Esc).await;
    open(&mut ducky, "simple question").await;
    assert!(
        ducky.text().contains("completed answer"),
        "the provider turn must have completed"
    );
    open(&mut ducky, "/usage").await;
    assert!(
        ducky.text().contains("25%"),
        "turn without quota erased the native sample: {}",
        ducky.text()
    );
    assert!(
        !fixture.quota_snapshot().is_empty(),
        "router lost the same account sample"
    );
}

#[tokio::test]
async fn preserving_vibe_context_keeps_it_out_of_subscription_routing() {
    use ducky_cli::usage::quota::{ProviderMetadata, QuotaSource, QuotaWindow};
    let (fixture, _) = Fixture::new()
        .with_directory_trust(ducky_cli::trust::Trust::Trusted)
        .answering(ProviderId::Mistral, "completed answer");
    let fixture = fixture.with_quota(
        ProviderId::Mistral,
        ProviderMetadata {
            model: None,
            quota_windows: vec![QuotaWindow {
                label: "session context".into(),
                used_percent: Some(25.0),
                window_minutes: None,
                resets_at: None,
                source: QuotaSource::ProviderReported,
            }],
        },
    );
    let mut ducky = fixture.harness_sized(100, 40);
    open(&mut ducky, "simple question").await;
    assert!(
        ducky.text().contains("completed answer"),
        "the provider turn must have completed"
    );
    open(&mut ducky, "/usage").await;
    let frame = ducky.text();
    assert!(
        frame.contains("session context") && frame.contains("25%"),
        "{frame}"
    );
    assert!(
        fixture.quota_snapshot().is_empty(),
        "session context must never rank subscription quota"
    );
}
