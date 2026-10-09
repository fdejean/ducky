//! Explicit opt-in inspection of a synthetic provider-written Cursor store.
use ducky_cli::history::{CursorHistory, ProviderHistory};
#[test]
#[ignore = "requires an explicitly selected synthetic Cursor session store"]
fn selected_synthetic_native_store_matches_the_real_provider_projection() {
    let root =
        std::env::var_os("DUCKY_CURSOR_TEST_STORE_ROOT").expect("set synthetic Cursor config root");
    let id = std::env::var("DUCKY_CURSOR_TEST_SESSION").expect("set synthetic session ID");
    let history = CursorHistory::new(root.into());
    let summary = history
        .find(&id)
        .unwrap()
        .expect("selected native session exists");
    let transcript = history.load(&summary).unwrap();
    assert!(
        transcript
            .messages
            .iter()
            .any(|message| message.text.contains("DUCKY7319")),
        "synthetic provider marker missing"
    );
    assert!(
        transcript
            .messages
            .iter()
            .any(|message| message.text == "DUCKY7319"),
        "synthetic assistant answer missing"
    );
}
