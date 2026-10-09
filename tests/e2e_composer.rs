//! Writing the prompt: the editing keys, and naming a file in it.
//!
//! `ui/composer.rs` tests these against the composer directly. These press them
//! through `App::key`, which is the layer that decides an editing key is an
//! editing key at all — the same layer that decided Up was a history walk.

use crossterm::event::{KeyCode, KeyModifiers};
use ducky_cli::ProviderId;
use ducky_cli::ui::harness::Fixture;

const CONTROL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;

#[tokio::test]
async fn ctrl_w_deletes_the_word_before_the_cursor() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();

    ducky.type_text("refactor the parser").await;
    ducky.press_with(KeyCode::Char('w'), CONTROL).await;

    assert_eq!(ducky.composer(), "refactor the ");
}

#[tokio::test]
async fn ctrl_u_deletes_to_the_start_and_ctrl_k_to_the_end() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();

    ducky.type_text("keep this").await;
    ducky.press_with(KeyCode::Char('u'), CONTROL).await;
    assert_eq!(ducky.composer(), "", "Ctrl+U cleared to the start");

    ducky.type_text("keep this").await;
    ducky.press_with(KeyCode::Char('a'), CONTROL).await;
    ducky.press_with(KeyCode::Char('k'), CONTROL).await;
    assert_eq!(ducky.composer(), "", "Ctrl+K cleared to the end");
}

#[tokio::test]
async fn ctrl_a_and_ctrl_e_jump_to_the_ends_of_the_line() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();

    ducky.type_text("middle").await;
    ducky.press_with(KeyCode::Char('a'), CONTROL).await;
    ducky.type_text(">").await;
    assert_eq!(ducky.composer(), ">middle", "Ctrl+A went to the start");

    ducky.press_with(KeyCode::Char('e'), CONTROL).await;
    ducky.type_text("<").await;
    assert_eq!(ducky.composer(), ">middle<", "Ctrl+E went to the end");
}

#[tokio::test]
async fn ctrl_z_undoes_the_prompt_and_ctrl_y_puts_it_back() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();

    ducky.type_text("something worth taking back").await;
    let typed = ducky.composer().to_owned();

    ducky.press_with(KeyCode::Char('z'), CONTROL).await;
    assert_ne!(ducky.composer(), typed, "Ctrl+Z undid something");

    ducky.press_with(KeyCode::Char('y'), CONTROL).await;
    assert_eq!(ducky.composer(), typed, "Ctrl+Y put it back");
}

/// Alt+Enter adds a line rather than sending. The whole point is that it does
/// *not* send, so the draft has to still be there afterwards.
#[tokio::test]
async fn alt_enter_adds_a_line_without_sending() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();

    ducky.type_text("first line").await;
    ducky.press_with(KeyCode::Enter, ALT).await;
    ducky.type_text("second line").await;

    assert_eq!(
        ducky.composer(),
        "first line\nsecond line",
        "Alt+Enter drafted a newline instead of sending"
    );
}

/// A bracketed paste is one composer edit, even when its body contains the
/// newlines that bare Enter uses to submit. Sending it must therefore start one
/// turn with the complete text, rather than one turn per pasted line.
#[tokio::test]
async fn a_multiline_paste_is_sent_as_one_prompt() {
    let (fixture, claude) = Fixture::new().answering(ProviderId::Claude, "done");
    let mut ducky = fixture.harness_sized(100, 40);
    let prompt = "first line\nsecond line\nthird line";

    ducky.paste(prompt);
    assert_eq!(
        ducky.composer(),
        prompt,
        "the complete paste remains one draft"
    );

    ducky.press(KeyCode::Enter).await;

    assert_eq!(
        claude.prompts().len(),
        1,
        "the paste started exactly one turn"
    );
    assert!(
        claude.prompts()[0].contains(prompt),
        "the one turn received every pasted line: {:?}",
        claude.prompts()[0]
    );
}

/// Inside a multi-line draft, Up and Down move between its lines — they are
/// neither a history walk nor a transcript scroll while there is a draft with
/// somewhere to move within it.
#[tokio::test]
async fn up_and_down_move_within_a_multi_line_draft() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();
    ducky.seed_prompts(["an older prompt"]);

    ducky.type_text("top").await;
    ducky.press_with(KeyCode::Enter, ALT).await;
    ducky.type_text("bottom").await;

    // Up belongs to the draft here, not to the history that also exists.
    ducky.press(KeyCode::Up).await;
    ducky.type_text("!").await;

    assert_eq!(
        ducky.composer(),
        "top!\nbottom",
        "Up moved to the first line of the draft rather than recalling a prompt"
    );
}

#[tokio::test]
async fn alt_arrows_move_a_word_at_a_time() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();

    ducky.type_text("one two three").await;
    ducky.press_with(KeyCode::Left, ALT).await;
    ducky.type_text("-").await;

    assert_eq!(
        ducky.composer(),
        "one two -three",
        "Alt+Left went back one word, not one character"
    );
}

/// `@` names a file in the prompt, and the interface says whether it is really
/// there — the point being that a mention of a file that does not exist should
/// not look the same as one that does.
#[tokio::test]
async fn an_at_mention_offers_the_files_that_are_really_there() {
    let fixture = Fixture::new();
    std::fs::write(fixture.working_directory().join("findable.txt"), "contents")
        .expect("write a file into the working directory");

    let mut ducky = fixture.harness_sized(100, 40);
    ducky.type_text("look at @find").await;

    let screen = ducky.text();
    assert!(
        screen.contains("findable.txt"),
        "the mention found the file that is there: {screen}"
    );
}

#[tokio::test]
async fn an_empty_composer_sends_nothing() {
    let fixture = Fixture::new();
    let mut ducky = fixture.harness();
    let before = ducky.text();

    ducky.press(KeyCode::Enter).await;

    assert_eq!(
        before,
        ducky.text(),
        "Enter on an empty composer did nothing at all"
    );
}
