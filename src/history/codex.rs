//! Codex's chat store: append-only rollout files, one per thread, under a date
//! hierarchy.

use super::{
    ChatMessage, ChatRole, ChatSummary, ChatTranscript, HistoryScope, ProviderHistory,
    SUMMARY_SCAN_LINES, files_with_extension_recursive, json_lines, message, modified_at,
    newest_first, text_at, title_or_placeholder, transcript,
};
use crate::provider::ProviderId;
use anyhow::Result;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Codex: append-only rollout files, one per thread, under a date hierarchy.
pub struct CodexHistory {
    root: PathBuf,
}

impl CodexHistory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn summarize(&self, path: &Path, scope: &HistoryScope) -> Option<ChatSummary> {
        let mut native_id = None;
        let mut working_directory = None;
        let mut title = None;
        for value in json_lines(path, SUMMARY_SCAN_LINES) {
            if value.get("type").and_then(Value::as_str) == Some("session_meta") {
                let payload = value.get("payload")?;
                // A rollout spawned by a sub-agent is not a chat the user held.
                if payload.pointer("/source/subagent").is_some() {
                    return None;
                }
                // `id` is this thread; `session_id` may point at a parent thread.
                native_id = text_at(payload, "id")
                    .or_else(|| text_at(payload, "session_id"))
                    .map(str::to_owned);
                working_directory = text_at(payload, "cwd").map(PathBuf::from);
            }
            if title.is_none()
                && let Some(message) = codex_message(&value)
                && message.role == ChatRole::User
            {
                title = Some(message.text);
            }
            if native_id.is_some() && title.is_some() {
                break;
            }
        }
        if !scope.accepts(working_directory.as_deref()) {
            return None;
        }
        Some(ChatSummary {
            provider: ProviderId::Codex,
            native_id: native_id?,
            title: title_or_placeholder(title),
            working_directory,
            updated_at: modified_at(path),
            source: path.to_path_buf(),
        })
    }
}

impl ProviderHistory for CodexHistory {
    fn provider(&self) -> ProviderId {
        ProviderId::Codex
    }

    fn list(&self, scope: &HistoryScope, limit: usize) -> Result<Vec<ChatSummary>> {
        // Rollouts are nested as YYYY/MM/DD, and the working directory only
        // appears inside the file, so every candidate is inspected newest first.
        let mut files = files_with_extension_recursive(&self.root, "jsonl", 8);
        newest_first(&mut files);
        Ok(files
            .iter()
            .filter_map(|path| self.summarize(path, scope))
            .take(limit)
            .collect())
    }

    fn load(&self, summary: &ChatSummary) -> Result<ChatTranscript> {
        let messages = json_lines(&summary.source, usize::MAX)
            .filter_map(|value| codex_message(&value))
            .collect::<Vec<_>>();
        Ok(transcript(summary.clone(), messages))
    }
}

fn codex_message(value: &Value) -> Option<ChatMessage> {
    if value.get("type").and_then(Value::as_str) != Some("event_msg") {
        return None;
    }
    let payload = value.get("payload")?;
    let role = match payload.get("type").and_then(Value::as_str)? {
        "user_message" => ChatRole::User,
        "agent_message" => ChatRole::Assistant,
        _ => return None,
    };
    let text = text_at(payload, "message")?.trim().to_owned();
    message(role, text)
}
