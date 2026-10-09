//! OpenCode v2's native SQLite chat projection, opened read-only.
//!
//! Schema grounded in anomalyco/opencode v2.0.26 packages/core/src/session/sql.ts
//! and packages/schema/src/session-message.ts. No CLI, background service, model,
//! migration, or credential lookup is needed to browse provider conversations.
use super::{
    ChatRole, ChatSummary, ChatTranscript, HistoryScope, ProviderHistory, TRANSCRIPT_MESSAGE_LIMIT,
    join_text_blocks, message, title_or_placeholder, transcript,
};
use crate::ProviderId;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;
use std::{path::PathBuf, time::Duration};

const MAX_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024 * 1024;

pub struct OpenCodeHistory {
    database: PathBuf,
}

impl OpenCodeHistory {
    pub fn new(database: PathBuf) -> Self {
        Self { database }
    }

    fn open(&self) -> Result<Option<Connection>> {
        if !self.database.is_file() {
            return Ok(None);
        }
        let connection = Connection::open_with_flags(
            &self.database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(Duration::from_millis(250))?;
        Ok(Some(connection))
    }

    fn summary(&self, row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<ChatSummary>> {
        let native_id: String = row.get(0)?;
        let directory: String = row.get(2)?;
        let updated: i64 = row.get(3)?;
        if native_id.is_empty() {
            return Ok(None);
        }
        Ok(
            DateTime::<Utc>::from_timestamp_millis(updated).map(|updated_at| ChatSummary {
                provider: ProviderId::OpenCode,
                native_id,
                title: title_or_placeholder(row.get(1).ok().flatten()),
                working_directory: (!directory.is_empty()).then(|| PathBuf::from(directory)),
                updated_at,
                source: self.database.clone(),
            }),
        )
    }
}

impl ProviderHistory for OpenCodeHistory {
    fn provider(&self) -> ProviderId {
        ProviderId::OpenCode
    }

    fn list(&self, scope: &HistoryScope, limit: usize) -> Result<Vec<ChatSummary>> {
        let Some(connection) = self.open()? else {
            return Ok(Vec::new());
        };
        let directory = match scope {
            HistoryScope::Directory(path) => Some(path.to_string_lossy().into_owned()),
            HistoryScope::Anywhere => None,
        };
        let mut query = connection.prepare("SELECT id,substr(title,1,1024),directory,time_updated FROM session_v2 WHERE parent_id IS NULL AND length(id)<=1024 AND length(directory)<=8192 AND (?1 IS NULL OR directory=?1) ORDER BY time_updated DESC,id LIMIT ?2")?;
        let rows = query.query_map(
            params![directory, i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| self.summary(row),
        )?;
        Ok(rows.filter_map(Result::ok).flatten().collect())
    }

    fn find(&self, native_id: &str) -> Result<Option<ChatSummary>> {
        let Some(connection) = self.open()? else {
            return Ok(None);
        };
        let mut query = connection.prepare("SELECT id,substr(title,1,1024),directory,time_updated FROM session_v2 WHERE id=?1 AND parent_id IS NULL")?;
        let mut rows = query.query([native_id])?;
        rows.next()?
            .map(|row| self.summary(row))
            .transpose()
            .map(Option::flatten)
            .map_err(Into::into)
    }

    fn load(&self, summary: &ChatSummary) -> Result<ChatTranscript> {
        ensure!(
            summary.provider == self.provider() && summary.source == self.database,
            "OpenCode chat belongs to a different history store"
        );
        let connection = self
            .open()?
            .context("OpenCode history database is missing")?;
        ensure!(
            self.find(&summary.native_id)?.is_some(),
            "OpenCode session no longer exists"
        );
        // Fetch bounded projection records; synthetic context, tools, reasoning,
        // commands, and child sessions never become user conversation text.
        let mut query = connection.prepare("SELECT type,data FROM session_message WHERE session_id=?1 AND type IN ('user','assistant') AND length(CAST(data AS BLOB))<=?2 ORDER BY seq DESC LIMIT ?3")?;
        let rows = query.query_map(
            params![
                summary.native_id,
                MAX_MESSAGE_BYTES as i64,
                (TRANSCRIPT_MESSAGE_LIMIT + 1) as i64
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        let mut messages = Vec::new();
        let mut bytes = 0usize;
        let oversized: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM session_message WHERE session_id=?1 AND type IN ('user','assistant') AND length(CAST(data AS BLOB))>?2)",
            params![summary.native_id, MAX_MESSAGE_BYTES as i64], |row| row.get(0)
        )?;
        let mut truncated = oversized;
        for row in rows {
            let Ok((kind, data)) = row else {
                continue;
            };
            bytes = bytes.saturating_add(data.len());
            if bytes > MAX_TRANSCRIPT_BYTES {
                truncated = true;
                break;
            }
            let Ok(value) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            let parsed = if kind == "user" {
                value
                    .get("text")
                    .and_then(Value::as_str)
                    .and_then(|text| message(ChatRole::User, text.to_owned()))
            } else {
                value
                    .get("content")
                    .and_then(Value::as_array)
                    .and_then(|content| message(ChatRole::Assistant, join_text_blocks(content)))
            };
            if let Some(message) = parsed {
                messages.push(message);
            }
        }
        messages.reverse();
        let mut result = transcript(summary.clone(), messages);
        result.truncated |= truncated;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_store_is_scoped_prose_only_and_exact_lookup_survives_picker_limit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("opencode.db");
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch("CREATE TABLE session_v2(id TEXT,title TEXT,directory TEXT,time_updated INTEGER,parent_id TEXT); CREATE TABLE session_message(session_id TEXT,type TEXT,seq INTEGER,data TEXT);").unwrap();
        for (id, cwd, time, parent) in [
            ("ses_exact", "/project", 1000, None),
            ("ses_new", "/project", 2000, None),
            ("ses_other", "/elsewhere", 3000, None),
            ("ses_child", "/project", 4000, Some("ses_exact")),
        ] {
            connection
                .execute(
                    "INSERT INTO session_v2 VALUES (?1,?1,?2,?3,?4)",
                    params![id, cwd, time, parent],
                )
                .unwrap();
        }
        for (seq, kind, data) in [
            (1, "user", r#"{"text":"Question","files":[]}"#),
            (2, "synthetic", r#"{"text":"injected"}"#),
            (
                3,
                "assistant",
                r#"{"content":[{"type":"reasoning","text":"hidden"},{"type":"tool","text":"tool output"},{"type":"text","text":"Answer"}]}"#,
            ),
            (4, "assistant", "broken"),
        ] {
            connection
                .execute(
                    "INSERT INTO session_message VALUES ('ses_exact',?1,?2,?3)",
                    params![kind, seq, data],
                )
                .unwrap();
        }
        drop(connection);
        let before = std::fs::read(&path).unwrap();
        let reader = OpenCodeHistory::new(path.clone());
        let listed = reader
            .list(&HistoryScope::Directory("/project".into()), 1)
            .unwrap();
        assert_eq!(listed[0].native_id, "ses_new");
        let summary = reader.find("ses_exact").unwrap().unwrap();
        let restored = reader.load(&summary).unwrap();
        assert_eq!(
            restored
                .messages
                .iter()
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            ["Question", "Answer"]
        );
        assert_eq!(
            std::fs::read(path).unwrap(),
            before,
            "history reads must not migrate or modify the database"
        );
        assert!(reader.find("ses_child").unwrap().is_none());
    }
    #[test]
    fn oversized_messages_are_skipped_and_latest_prose_remains_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("opencode.db");
        let mut connection = Connection::open(&path).unwrap();
        connection.execute_batch("CREATE TABLE session_v2(id TEXT,title TEXT,directory TEXT,time_updated INTEGER,parent_id TEXT); CREATE TABLE session_message(session_id TEXT,type TEXT,seq INTEGER,data TEXT); INSERT INTO session_v2 VALUES ('ses_bound','Bounded','/project',1000,NULL);").unwrap();
        let transaction = connection.transaction().unwrap();
        for index in 0..TRANSCRIPT_MESSAGE_LIMIT + 10 {
            transaction
                .execute(
                    "INSERT INTO session_message VALUES ('ses_bound','user',?1,?2)",
                    params![
                        index as i64,
                        serde_json::json!({"text":format!("prompt {index}")}).to_string()
                    ],
                )
                .unwrap();
        }
        transaction
            .execute(
                "INSERT INTO session_message VALUES ('ses_bound','user',1000,?1)",
                ["x".repeat(MAX_MESSAGE_BYTES + 1)],
            )
            .unwrap();
        transaction.commit().unwrap();
        drop(connection);
        let reader = OpenCodeHistory::new(path);
        let restored = reader
            .load(&reader.find("ses_bound").unwrap().unwrap())
            .unwrap();
        assert!(restored.truncated);
        assert_eq!(restored.messages.len(), TRANSCRIPT_MESSAGE_LIMIT);
        assert_eq!(restored.messages.first().unwrap().text, "prompt 10");
        assert_eq!(restored.messages.last().unwrap().text, "prompt 409");
    }

    #[test]
    fn missing_store_is_empty_without_creating_database() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("missing.db");
        let reader = OpenCodeHistory::new(path.clone());
        assert!(reader.list(&HistoryScope::Anywhere, 10).unwrap().is_empty());
        assert!(!path.exists());
    }
}
