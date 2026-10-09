//! Image paste exercises actual composer readers and structured provider inputs.
use crossterm::event::{KeyCode, KeyModifiers};
use ducky_cli::{ProviderId, ui::harness::Fixture};
use std::time::Duration;

const PIXEL: [u8; 4] = [255, 32, 0, 255];

#[tokio::test]
async fn clipboard_image_is_visible_and_sent_as_image_data_then_persisted() {
    let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "orange pixel");
    let mut app = fixture.harness();
    app.clipboard_image(1, 1, PIXEL.to_vec());
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    assert!(app.text().contains("image 1×1"), "{}", app.text());
    assert!(provider.prompts().is_empty(), "paste does not send");
    app.press(KeyCode::Enter).await;
    assert!(app.text().contains("orange pixel"), "{}", app.text());
    let attempts = provider.images();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].len(), 1);
    let image = &attempts[0][0];
    assert_eq!(image.media_type, "image/png");
    assert!(image.path.starts_with(fixture.working_directory()));
    assert_eq!(
        &std::fs::read(&image.path).unwrap()[..8],
        b"\x89PNG\r\n\x1a\n"
    );
    assert!(
        !app.text()
            .contains(&image.path.to_string_lossy().to_string())
    );
    let store = fixture.store();
    let saved = store.recent_conversations(None, 20).unwrap();
    let conversation = store.load_conversation(&saved[0].id).unwrap();
    assert_eq!(conversation.turns[0].images, attempts[0]);
}

#[tokio::test]
async fn image_chip_delete_and_undo_are_single_edits_and_deleted_images_are_not_sent() {
    let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "text only");
    let mut app = fixture.harness();
    app.clipboard_image(1, 1, PIXEL.to_vec());
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    app.press(KeyCode::Backspace).await;
    assert_eq!(app.composer(), "");
    app.press_with(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .await;
    assert!(app.text().contains("image 1×1"));
    app.press_with(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .await;
    assert_eq!(app.composer(), "");
    app.type_text("ordinary text").await;
    app.press(KeyCode::Enter).await;
    assert_eq!(provider.images(), vec![Vec::new()]);
}

#[tokio::test]
async fn redo_restores_attachment_identity_and_text_clipboard_remains_one_edit() {
    let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "image restored");
    let mut app = fixture.harness();
    app.clipboard_image(1, 1, PIXEL.to_vec());
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    app.press_with(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .await;
    app.press_with(KeyCode::Char('y'), KeyModifiers::CONTROL)
        .await;
    assert!(app.text().contains("image 1×1"));
    app.clipboard_text("\nquestion\nsecond line");
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    assert!(app.composer().contains("second line"));
    assert!(provider.prompts().is_empty());
    app.press_with(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .await;
    assert!(!app.composer().contains("question"));
    app.press(KeyCode::Enter).await;
    assert_eq!(provider.images()[0].len(), 1);
}

#[tokio::test]
async fn clipboard_image_pasted_midturn_belongs_only_to_the_queued_message() {
    let (fixture, provider) =
        Fixture::new().answering_slowly(ProviderId::Claude, "answered", Duration::from_millis(400));
    let mut app = fixture.harness();
    app.type_text("first ordinary question").await;
    app.clipboard_image(1, 1, PIXEL.to_vec());
    app.queue_key_after(1, KeyCode::Char('v'), KeyModifiers::CONTROL);
    app.queue_key_after(1, KeyCode::Enter, KeyModifiers::NONE);
    app.press(KeyCode::Enter).await;
    assert!(app.frames().iter().any(|frame| frame.contains("image 1×1")));
    let attempts = provider.images();
    assert_eq!(attempts.len(), 2, "{:?}", provider.prompts());
    assert!(attempts[0].is_empty());
    assert_eq!(attempts[1].len(), 1);
}

#[tokio::test]
async fn invalid_clipboard_image_preserves_draft_and_panel_owns_clipboard_keys() {
    let fixture = Fixture::new();
    let mut app = fixture.harness();
    app.type_text("keep draft").await;
    app.clipboard_image(2, 2, PIXEL.to_vec());
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    assert_eq!(app.composer(), "keep draft");
    assert!(app.text().contains("Cannot paste clipboard"));
    app.press_with(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .await;
    app.type_text("/status").await;
    app.press(KeyCode::Enter).await;
    app.clipboard_image(1, 1, PIXEL.to_vec());
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    app.press(KeyCode::Esc).await;
    assert_eq!(app.composer(), "");
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    assert!(
        app.text().contains("image 1×1"),
        "modal did not consume clipboard"
    );
}

#[tokio::test]
async fn retry_retains_images_even_for_failed_unrecorded_turns() {
    let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "");
    provider.fail_with("unsupported fixture image");
    let mut app = fixture.harness();
    app.clipboard_image(1, 1, PIXEL.to_vec());
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    app.press(KeyCode::Enter).await;
    assert!(app.text().contains("Request failed"));
    assert!(app.composer().contains("image 1×1"), "{}", app.composer());
    app.press_with(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .await;
    app.type_text("/retry").await;
    app.press(KeyCode::Enter).await;
    let attempts = provider.images();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0], attempts[1]);
    assert_eq!(attempts[1].len(), 1);
}

#[tokio::test]
async fn workspace_resume_modal_rejects_both_image_and_terminal_text_paste() {
    use ducky_cli::{session::Conversation, worktree::SessionWorktree};
    let fixture = Fixture::new();
    let original = fixture.working_directory().join("original");
    let isolated = fixture.working_directory().join("isolated");
    std::fs::create_dir_all(&original).unwrap();
    std::fs::create_dir_all(&isolated).unwrap();
    let mut saved = Conversation::new(isolated.clone());
    saved.name = Some("Image ownership workspace".into());
    saved.worktree = Some(SessionWorktree {
        original_directory: original,
        path: isolated,
        branch: "ducky/imagefixture".into(),
        base: String::new(),
    });
    fixture.store().save_conversation(&saved).unwrap();
    let mut app = fixture.harness_sized(100, 40);
    app.type_text("/resume").await;
    app.press(KeyCode::Enter).await;
    app.wait_for_history().await;
    app.type_text("Image ownership workspace").await;
    app.press(KeyCode::Enter).await;
    assert!(app.text().contains("Where should this session continue?"));
    app.clipboard_image(1, 1, PIXEL.to_vec());
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    app.paste("invisible terminal paste");
    app.press(KeyCode::Esc).await;
    assert_eq!(app.composer(), "");
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    assert!(app.text().contains("image 1×1"));
}

#[tokio::test]
async fn native_restore_provider_conflict_keeps_the_original_image_chip() {
    use ducky_cli::session::{Conversation, NativeOrigin, Turn};
    let fixture = Fixture::new();
    let mut conversation = Conversation::new(fixture.working_directory().to_path_buf());
    conversation.native_origin = Some(NativeOrigin {
        provider: ProviderId::Claude,
        session_id: "native-image-fixture".into(),
    });
    conversation.record(Turn::new("original prompt".into(), Vec::new()));
    conversation.name = Some("Native image conflict".into());
    fixture.store().save_conversation(&conversation).unwrap();
    let mut app = fixture.harness_sized(100, 40);
    app.type_text("/resume").await;
    app.press(KeyCode::Enter).await;
    app.wait_for_history().await;
    app.type_text("Native image conflict").await;
    app.press(KeyCode::Enter).await;
    app.type_text("/use codex").await;
    app.press(KeyCode::Enter).await;
    app.clipboard_image(1, 1, PIXEL.to_vec());
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    app.press(KeyCode::Enter).await;
    assert!(app.text().contains("Provider selection conflict"));
    assert!(app.composer().contains("image 1×1"));
}

#[tokio::test]
async fn retry_preserves_duplicate_bitmap_attachments_as_distinct_inputs() {
    let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "two identical images");
    let mut app = fixture.harness();
    for _ in 0..2 {
        app.clipboard_image(1, 1, PIXEL.to_vec());
        app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
            .await;
    }
    assert!(app.text().contains("#1 image"));
    assert!(app.text().contains("#2 image"));
    app.press(KeyCode::Enter).await;
    assert_eq!(provider.images()[0].len(), 2);
    app.type_text("/retry").await;
    app.press(KeyCode::Enter).await;
    let attempts = provider.images();
    // The fixture does not announce a native session, so the second attempt also
    // receives both prior images as conversation context, then both current inputs.
    assert_eq!(attempts[1].len(), 4);
    assert_eq!(&attempts[1][2..], attempts[0]);
}

#[tokio::test]
async fn fork_and_history_recall_restore_editable_image_chips() {
    for fork in [false, true] {
        let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "seen");
        let mut app = fixture.harness();
        app.clipboard_image(1, 1, PIXEL.to_vec());
        app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
            .await;
        app.press(KeyCode::Enter).await;
        if fork {
            app.type_text("/fork").await;
            app.press(KeyCode::Enter).await;
            assert!(app.text().contains("Forked"));
        } else {
            app.press(KeyCode::Up).await;
        }
        assert!(app.composer().contains("image"));
        assert!(
            app.composer().contains('#'),
            "editable chip, not a display marker"
        );
        app.press(KeyCode::Enter).await;
        let attempts = provider.images();
        assert_eq!(attempts.len(), 2);
        let expected = if fork { 1 } else { 2 }; // recalled turn also has prior context
        assert_eq!(attempts[1].len(), expected);
        assert_eq!(attempts[1].last(), attempts[0].first());
    }
}

#[tokio::test]
async fn a_missing_persisted_image_preserves_the_draft_without_starting_a_provider() {
    let (fixture, provider) = Fixture::new().answering(ProviderId::Claude, "must not run");
    let mut app = fixture.harness();
    app.clipboard_image(1, 1, PIXEL.to_vec());
    app.press_with(KeyCode::Char('v'), KeyModifiers::CONTROL)
        .await;
    let path = std::fs::read_dir(fixture.working_directory().join("attachments"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::remove_file(path).unwrap();
    app.press(KeyCode::Enter).await;
    assert!(provider.prompts().is_empty());
    assert!(app.text().contains("reading image attachment"));
    assert!(app.composer().contains("image 1×1"));
}
