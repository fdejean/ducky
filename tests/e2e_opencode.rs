//! The fourth provider uses the same real keyboard/restore flow and isolated stores.
use crossterm::event::KeyCode;
use ducky_cli::{
    ProviderId,
    history::{HistoryIndex, OpenCodeHistory},
    trust::Trust,
    ui::harness::{Fixture, Harness},
};
use rusqlite::{Connection, params};

async fn send(ducky: &mut Harness<'_>, text: &str) {
    ducky.type_text(text).await;
    ducky.press(KeyCode::Enter).await;
}

#[tokio::test]
async fn opencode_native_restore_pins_provider_and_continues_exact_session() {
    let fixture = Fixture::new().with_directory_trust(Trust::Trusted);
    let path = fixture.working_directory().join("native-opencode.db");
    let connection = Connection::open(&path).unwrap();
    connection.execute_batch("CREATE TABLE session_v2(id TEXT,title TEXT,directory TEXT,time_updated INTEGER,parent_id TEXT); CREATE TABLE session_message(session_id TEXT,type TEXT,seq INTEGER,data TEXT);").unwrap();
    connection
        .execute(
            "INSERT INTO session_v2 VALUES ('ses_fixture','OpenCode native fixture',?1,2000,NULL)",
            params![fixture.working_directory().to_string_lossy()],
        )
        .unwrap();
    connection.execute_batch(r#"INSERT INTO session_message VALUES ('ses_fixture','user',1,'{"text":"Remember OPENCODE-NATIVE"}'); INSERT INTO session_message VALUES ('ses_fixture','assistant',2,'{"content":[{"type":"text","text":"OPENCODE-NATIVE"}]}');"#).unwrap();
    drop(connection);
    let fixture = fixture.with_history(HistoryIndex::new(vec![Box::new(OpenCodeHistory::new(
        path,
    ))]));
    let (fixture, open) = fixture.answering(ProviderId::OpenCode, "OpenCode continued");
    let (fixture, claude) = fixture.answering(ProviderId::Claude, "wrong provider");
    let mut ducky = fixture.harness_sized(80, 32);
    send(&mut ducky, "/resume opencode").await;
    ducky.wait_for_history().await;
    assert!(
        ducky.text().contains("OpenCode native fixture"),
        "{}",
        ducky.text()
    );
    ducky.press(KeyCode::Enter).await;
    assert!(ducky.text().contains("OPENCODE-NATIVE"), "{}", ducky.text());
    send(&mut ducky, "continue exactly").await;
    assert!(
        ducky.text().contains("OpenCode continued"),
        "{}",
        ducky.text()
    );
    assert_eq!(open.prompts(), ["continue exactly"]);
    assert_eq!(open.resumes(), [Some("ses_fixture".to_owned())]);
    assert!(claude.prompts().is_empty());
}

#[tokio::test]
async fn opencode_can_be_selected_and_quota_name_remains_separated() {
    let fixture = Fixture::new().with_directory_trust(Trust::Trusted);
    let (fixture, open) = fixture.answering(ProviderId::OpenCode, "Fourth provider answer");
    let mut ducky = fixture.harness_sized(80, 32);
    send(&mut ducky, "/use opencode").await;
    send(&mut ducky, "small task").await;
    assert!(
        ducky.text().contains("Fourth provider answer"),
        "{}",
        ducky.text()
    );
    assert_eq!(open.prompts(), ["small task"]);
    send(&mut ducky, "/status").await;
    ducky.press(KeyCode::Right).await;
    ducky.press(KeyCode::Right).await;
    assert!(
        ducky.text().contains("OpenCode not checked")
            || ducky.text().contains("OpenCode available"),
        "{}",
        ducky.text()
    );
    assert!(
        ducky.text().contains("0/5 providers report live quota"),
        "{}",
        ducky.text()
    );
}

#[tokio::test]
async fn recorded_opencode_subagent_is_visible_and_can_be_unfolded() {
    let fixture = Fixture::new().with_directory_trust(Trust::Trusted);
    let (fixture, provider) = fixture.answering(ProviderId::OpenCode, "Parent done");
    let mut transcoder = ducky_cli::transcode::acp();
    let mut events = Vec::new();
    for line in include_str!("fixtures/streams/opencode_child_acp.jsonl").lines() {
        transcoder.line(line, &mut events);
    }
    provider.narrate(events);
    let mut ducky = fixture.harness_sized(100, 45);
    send(&mut ducky, "/use opencode").await;
    send(&mut ducky, "inspect synthetic marker with a child agent").await;
    let collapsed = ducky.text();
    assert!(collapsed.contains("Read marker file"), "{collapsed}");
    assert_eq!(
        collapsed.matches("DUCKY_CHILD_5319").count(),
        1,
        "completed child prose stays under its collapsed child: {collapsed}"
    );
    send(&mut ducky, "/details thinking").await;
    let unfolded = ducky.text();
    assert_eq!(
        unfolded.matches("DUCKY_CHILD_5319").count(),
        2,
        "unfolding exposes the child's own prose without flattening it into the parent: {unfolded}"
    );
    assert!(unfolded.contains("read"), "{unfolded}");
}
