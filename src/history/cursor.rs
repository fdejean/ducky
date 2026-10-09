//! Cursor 2026.10.01 ACP stores: read-only SQLite blobs and metadata.
//!
//! The installed agent-kv/generated agent.v1 schemas define a content-addressed
//! protobuf graph. Read only its conversation projection: root.turns (8), agent
//! turn (1), user blob (1), step blobs (2), assistant step/message text (1/1).
//! Unknown fields are skipped. Tools, thinking, shell turns and simulated prompts
//! never become conversation. No CLI, migrations, credentials or models run here.
use super::{
    ChatRole, ChatSummary, ChatTranscript, HistoryScope, ProviderHistory, TRANSCRIPT_MESSAGE_LIMIT,
    message, modified_at, title_or_placeholder, transcript,
};
use crate::ProviderId;
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const BLOB_LIMIT: usize = 4 * 1024 * 1024;
const LOAD_BUDGET: usize = 32 * 1024 * 1024;
const CANDIDATE_LIMIT: usize = 4096;
const SCAN_TIME: Duration = Duration::from_secs(2);

pub struct CursorHistory {
    root: PathBuf,
}
impl CursorHistory {
    /// Cursor's config root, containing `acp-sessions` and `chats`.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
    fn candidates(&self) -> Vec<PathBuf> {
        let pool = self.root.join("acp-sessions");
        if !plain_directory(&self.root) || !plain_directory(&pool) {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(pool) else {
            return Vec::new();
        };
        let mut paths = entries
            .take(CANDIDATE_LIMIT)
            .filter_map(|entry| {
                let entry = entry.ok()?;
                entry.file_type().ok()?.is_dir().then(|| entry.path())
            })
            .collect::<Vec<_>>();
        paths.sort_by_key(|path| std::cmp::Reverse(modified_at(path)));
        paths
    }
    fn summarize(&self, directory: &Path, scope: &HistoryScope) -> Option<ChatSummary> {
        if !plain_directory(&self.root)
            || !plain_directory(&self.root.join("acp-sessions"))
            || !plain_directory(directory)
        {
            return None;
        }
        let database = directory.join("store.db");
        let connection = open(&database).ok()?;
        let metadata = metadata(&connection).ok()?;
        if metadata
            .get("subagentInfo")
            .is_some_and(|value| !value.is_null())
        {
            return None;
        }
        let native_id = metadata.get("agentId")?.as_str()?;
        if !valid_id(native_id) || directory.file_name()?.to_str()? != native_id {
            return None;
        }
        let sidecar = document(&directory.join("meta.json"));
        if sidecar
            .as_ref()
            .and_then(|value| value.get("isSubagent"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            return None;
        }
        let cwd = sidecar
            .as_ref()
            .and_then(|value| value.get("cwd"))
            .and_then(Value::as_str)
            .filter(|cwd| !cwd.is_empty())
            .map(PathBuf::from);
        if !scope.accepts(cwd.as_deref()) {
            return None;
        }
        let title = sidecar
            .as_ref()
            .and_then(|value| value.get("title"))
            .and_then(Value::as_str)
            .or_else(|| metadata.get("name").and_then(Value::as_str))
            .map(str::to_owned);
        Some(ChatSummary {
            provider: ProviderId::Cursor,
            native_id: native_id.to_owned(),
            title: title_or_placeholder(title),
            working_directory: cwd,
            updated_at: modified_at(&database),
            source: database,
        })
    }
}
impl ProviderHistory for CursorHistory {
    fn provider(&self) -> ProviderId {
        ProviderId::Cursor
    }
    fn list(&self, scope: &HistoryScope, limit: usize) -> Result<Vec<ChatSummary>> {
        let deadline = Instant::now() + SCAN_TIME;
        let mut chats = self
            .candidates()
            .iter()
            .take_while(|_| Instant::now() < deadline)
            .filter_map(|directory| self.summarize(directory, scope))
            .collect::<Vec<_>>();
        chats.sort_by_key(|chat| std::cmp::Reverse(chat.updated_at));
        chats.truncate(limit);
        Ok(chats)
    }
    fn find(&self, native_id: &str) -> Result<Option<ChatSummary>> {
        if !valid_id(native_id) {
            return Ok(None);
        }
        let acp = self.root.join("acp-sessions").join(native_id);
        Ok(self.summarize(&acp, &HistoryScope::Anywhere))
    }
    fn load(&self, summary: &ChatSummary) -> Result<ChatTranscript> {
        ensure!(
            summary.provider == ProviderId::Cursor
                && valid_id(&summary.native_id)
                && summary.source
                    == self
                        .root
                        .join("acp-sessions")
                        .join(&summary.native_id)
                        .join("store.db")
                && plain_directory(&self.root)
                && plain_directory(&self.root.join("acp-sessions"))
                && summary.source.parent().is_some_and(plain_directory),
            "Cursor chat belongs to a different history store"
        );
        let connection = open(&summary.source)?;
        let meta = metadata(&connection)?;
        ensure!(
            meta.get("agentId").and_then(Value::as_str) == Some(summary.native_id.as_str()),
            "Cursor session identity changed"
        );
        let root_id = meta
            .get("latestRootBlobId")
            .and_then(Value::as_str)
            .context("Cursor session has no conversation snapshot")?;
        if root_id.is_empty() {
            return Ok(transcript(summary.clone(), Vec::new()));
        }
        let mut budget = LOAD_BUDGET;
        let root = blob(&connection, root_id, &mut budget)?
            .context("Cursor conversation snapshot is missing")?;
        let fields = proto(&root)?;
        let turns = bytes(&fields, 8).collect::<Vec<_>>();
        let mut messages = Vec::new();
        let mut truncated = turns.len() > TRANSCRIPT_MESSAGE_LIMIT;
        let start = turns.len().saturating_sub(TRANSCRIPT_MESSAGE_LIMIT);
        for id in &turns[start..] {
            if budget == 0 {
                truncated = true;
                break;
            }
            let Some(turn) = blob(&connection, &hex(id), &mut budget)? else {
                continue;
            };
            let Ok(turn) = proto(&turn) else {
                continue;
            };
            let Some(agent) = bytes(&turn, 1).next() else {
                continue;
            };
            let Ok(agent) = proto(agent) else {
                continue;
            };
            let Some(user_id) = bytes(&agent, 1).next() else {
                continue;
            };
            let Some(user) = blob(&connection, &hex(user_id), &mut budget)? else {
                continue;
            };
            let Ok(user) = proto(&user) else {
                continue;
            };
            if user
                .iter()
                .any(|field| field.number == 5 && field.wire == 0 && field.data != [0])
                || user.iter().any(|field| field.number == 14)
            {
                continue;
            }
            let user_text = if let Some(text) = bytes(&user, 1).next() {
                String::from_utf8_lossy(text).into_owned()
            } else if let Some(id) = bytes(&user, 18).next() {
                blob(&connection, &hex(id), &mut budget)?
                    .map(|text| String::from_utf8_lossy(&text).into_owned())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            if let Some(user) = message(ChatRole::User, user_text) {
                messages.push(user);
            }
            let mut answer = String::new();
            for id in bytes(&agent, 2).take(4096) {
                if budget == 0 {
                    truncated = true;
                    break;
                }
                let Some(step) = blob(&connection, &hex(id), &mut budget)? else {
                    continue;
                };
                let Ok(step) = proto(&step) else {
                    continue;
                };
                let Some(assistant) = bytes(&step, 1).next() else {
                    continue;
                };
                let Ok(assistant) = proto(assistant) else {
                    continue;
                };
                if let Some(text) = bytes(&assistant, 1).next() {
                    answer.push_str(&String::from_utf8_lossy(text));
                }
            }
            if let Some(answer) = message(ChatRole::Assistant, answer) {
                messages.push(answer);
            }
        }
        let mut result = transcript(summary.clone(), messages);
        result.truncated |= truncated || budget == 0;
        Ok(result)
    }
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && !matches!(id, "." | "..")
}
fn plain_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
}
fn plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
}
fn open(path: &Path) -> Result<Connection> {
    ensure!(
        plain_file(path),
        "Cursor history database is missing or is not a regular file"
    );
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_millis(250))?;
    Ok(connection)
}
fn document(path: &Path) -> Option<Value> {
    if !plain_file(path) {
        return None;
    }
    let mut buffer = Vec::new();
    File::open(path)
        .ok()?
        .take(65_537)
        .read_to_end(&mut buffer)
        .ok()?;
    (buffer.len() <= 65_536)
        .then(|| serde_json::from_slice(&buffer).ok())
        .flatten()
}
fn metadata(connection: &Connection) -> Result<Value> {
    let encoded: String = connection.query_row(
        "SELECT value FROM meta WHERE key='0' AND length(value)<=1048576",
        [],
        |row| row.get(0),
    )?;
    Ok(serde_json::from_slice(&unhex(&encoded)?)?)
}
fn blob(connection: &Connection, id: &str, budget: &mut usize) -> Result<Option<Vec<u8>>> {
    use rusqlite::OptionalExtension;
    if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let data: Option<Vec<u8>> = connection
        .query_row(
            "SELECT data FROM blobs WHERE id=?1 AND length(data)<=?2",
            rusqlite::params![id, BLOB_LIMIT as i64],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(data) = &data {
        if data.len() > *budget {
            *budget = 0;
            return Ok(None);
        }
        *budget -= data.len();
    }
    Ok(data)
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn unhex(text: &str) -> Result<Vec<u8>> {
    ensure!(
        text.len().is_multiple_of(2) && text.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Cursor metadata is not valid hex"
    );
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| Ok(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?))
        .collect()
}
struct Field<'a> {
    number: u32,
    wire: u8,
    data: &'a [u8],
}
fn bytes<'a>(fields: &'a [Field<'a>], number: u32) -> impl Iterator<Item = &'a [u8]> {
    fields
        .iter()
        .filter(move |field| field.number == number && field.wire == 2)
        .map(|field| field.data)
}
fn varint(data: &[u8], cursor: &mut usize) -> Result<u64> {
    let mut number = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = *data.get(*cursor).context("Cursor protobuf is truncated")?;
        *cursor += 1;
        ensure!(shift < 63 || byte <= 1, "Cursor protobuf varint overflows");
        number |= u64::from(byte & 127) << shift;
        if byte & 128 == 0 {
            return Ok(number);
        }
    }
    bail!("Cursor protobuf varint is invalid")
}
fn proto(data: &[u8]) -> Result<Vec<Field<'_>>> {
    let mut cursor = 0usize;
    let mut fields = Vec::new();
    while cursor < data.len() {
        ensure!(
            fields.len() < 100_000,
            "Cursor protobuf has too many fields"
        );
        let tag = varint(data, &mut cursor)?;
        let number = u32::try_from(tag >> 3)?;
        ensure!(number > 0, "Cursor protobuf field zero is invalid");
        let wire = (tag & 7) as u8;
        let start = cursor;
        let length = match wire {
            0 => {
                varint(data, &mut cursor)?;
                cursor - start
            }
            1 => 8,
            2 => usize::try_from(varint(data, &mut cursor)?)?,
            5 => 4,
            _ => bail!("Cursor protobuf wire type is unsupported"),
        };
        let start = if wire == 2 { cursor } else { start };
        let end = start
            .checked_add(length)
            .context("Cursor protobuf length overflows")?;
        ensure!(end <= data.len(), "Cursor protobuf field is truncated");
        fields.push(Field {
            number,
            wire,
            data: &data[start..end],
        });
        cursor = end;
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn field(number: u8, data: &[u8]) -> Vec<u8> {
        let mut bytes = vec![(number << 3) | 2];
        let mut length = data.len();
        loop {
            let byte = (length & 127) as u8;
            length >>= 7;
            bytes.push(byte | if length > 0 { 128 } else { 0 });
            if length == 0 {
                break;
            }
        }
        bytes.extend_from_slice(data);
        bytes
    }
    fn seed(directory: &Path, id: &str) {
        std::fs::create_dir_all(directory).unwrap();
        let connection = Connection::open(directory.join("store.db")).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE meta(key TEXT,value TEXT); CREATE TABLE blobs(id TEXT,data BLOB);",
            )
            .unwrap();
        let metadata = serde_json::json!({"agentId":id,"name":"Cursor fixture","latestRootBlobId":hex(&[1;32])});
        connection
            .execute(
                "INSERT INTO meta VALUES ('0',?1)",
                [hex(metadata.to_string().as_bytes())],
            )
            .unwrap();
        let turn = [field(1, &[3; 32]), field(2, &[4; 32]), field(2, &[5; 32])].concat();
        for (id, data) in [
            (1, field(8, &[2; 32])),
            (2, field(1, &turn)),
            (3, field(1, b"Remember CURSOR-NATIVE")),
            (4, field(1, &field(1, b"CURSOR-NATIVE"))),
            (5, field(3, &field(1, b"private reasoning"))),
        ] {
            connection
                .execute(
                    "INSERT INTO blobs VALUES (?1,?2)",
                    rusqlite::params![hex(&[id; 32]), data],
                )
                .unwrap();
        }
        std::fs::write(
            directory.join("meta.json"),
            r#"{"cwd":"/project","title":"Cursor fixture"}"#,
        )
        .unwrap();
    }
    #[test]
    fn only_acp_stores_are_resumable_and_prose_load_never_changes_database() {
        let temp = tempfile::tempdir().unwrap();
        let acp = temp.path().join("acp-sessions/acp-id");
        let native = temp.path().join("chats/project-hash/native-id");
        seed(&acp, "acp-id");
        seed(&native, "native-id");
        let before = std::fs::read(acp.join("store.db")).unwrap();
        let reader = CursorHistory::new(temp.path().to_owned());
        assert_eq!(
            reader
                .list(&HistoryScope::Directory("/project".into()), 10)
                .unwrap()
                .len(),
            1
        );
        assert!(
            reader
                .list(&HistoryScope::Directory("/other".into()), 10)
                .unwrap()
                .is_empty()
        );
        assert!(reader.find("native-id").unwrap().is_none());
        let transcript = reader
            .load(&reader.find("acp-id").unwrap().unwrap())
            .unwrap();
        assert_eq!(
            transcript
                .messages
                .iter()
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            ["Remember CURSOR-NATIVE", "CURSOR-NATIVE"]
        );
        assert_eq!(std::fs::read(acp.join("store.db")).unwrap(), before);
        assert!(reader.find("../acp-id").unwrap().is_none());
    }
    #[test]
    fn picker_candidate_bound_does_not_prevent_direct_session_lookup() {
        let temp = tempfile::tempdir().unwrap();
        let pool = temp.path().join("acp-sessions");
        fs::create_dir_all(&pool).unwrap();
        for index in 0..CANDIDATE_LIMIT + 1 {
            fs::create_dir(pool.join(format!("candidate-{index}"))).unwrap();
        }
        seed(&pool.join("old-active-session"), "old-active-session");
        let reader = CursorHistory::new(temp.path().to_owned());
        assert_eq!(reader.candidates().len(), CANDIDATE_LIMIT);
        assert!(reader.find("old-active-session").unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn linked_pools_sessions_databases_and_sidecars_are_not_followed() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        seed(&outside.path().join("external"), "external");
        let pool = temp.path().join("acp-sessions");
        fs::create_dir(&pool).unwrap();
        let reader = CursorHistory::new(temp.path().to_owned());
        symlink(outside.path().join("external"), pool.join("external")).unwrap();
        assert!(reader.list(&HistoryScope::Anywhere, 10).unwrap().is_empty());
        assert!(reader.find("external").unwrap().is_none());
        let local = pool.join("local");
        seed(&local, "local");
        fs::remove_file(local.join("store.db")).unwrap();
        symlink(
            outside.path().join("external/store.db"),
            local.join("store.db"),
        )
        .unwrap();
        assert!(open(&local.join("store.db")).is_err());
        assert!(reader.find("local").unwrap().is_none());
        fs::remove_file(local.join("meta.json")).unwrap();
        symlink(
            outside.path().join("external/meta.json"),
            local.join("meta.json"),
        )
        .unwrap();
        assert!(document(&local.join("meta.json")).is_none());
        let linked = tempfile::tempdir().unwrap();
        symlink(&pool, linked.path().join("acp-sessions")).unwrap();
        let linked = CursorHistory::new(linked.path().to_owned());
        assert!(linked.list(&HistoryScope::Anywhere, 10).unwrap().is_empty());
        assert!(linked.find("external").unwrap().is_none());
    }

    #[test]
    fn malformed_wire_lengths_and_overflows_are_rejected_without_panicking() {
        for bytes in [vec![10, 255], vec![10, 127], vec![0], vec![255; 11]] {
            assert!(proto(&bytes).is_err());
        }
        let temp = tempfile::tempdir().unwrap();
        let reader = CursorHistory::new(temp.path().join("missing"));
        assert!(reader.list(&HistoryScope::Anywhere, 20).unwrap().is_empty());
        assert!(!temp.path().join("missing").exists());
    }
}
