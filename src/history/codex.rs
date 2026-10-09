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

    fn find(&self, native_id: &str) -> Result<Option<ChatSummary>> {
        if native_id.is_empty() || native_id.contains(['/', '\\']) {
            return Ok(None);
        }
        let suffix = format!("-{native_id}");
        let mut candidates = files_with_extension_recursive(&self.root, "jsonl", 8)
            .into_iter()
            .filter(|path| {
                path.file_stem()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name == native_id || name.ends_with(&suffix))
            })
            .collect::<Vec<_>>();
        newest_first(&mut candidates);
        // A matching filename is only a hint. The recorded thread id is the
        // authority, and sub-agent rollouts still must be excluded.
        Ok(candidates
            .iter()
            .filter_map(|path| self.summarize(path, &HistoryScope::Anywhere))
            .find(|summary| summary.native_id == native_id))
    }

    fn load(&self, summary: &ChatSummary) -> Result<ChatTranscript> {
        // Older rollouts may record the same message in both formats. A mirror
        // is adjacent in the message stream (non-message events are ignored).
        // Do not deduplicate globally: a later turn may repeat the same words.
        let mut messages: Vec<(bool, ChatMessage)> = Vec::new();
        for value in json_lines(&summary.source, usize::MAX) {
            let Some(message) = codex_message(&value) else {
                continue;
            };
            let modern = value.get("type").and_then(Value::as_str) == Some("response_item");
            if let Some((previous_modern, previous)) = messages.last_mut()
                && *previous_modern != modern
                && *previous == message
            {
                *previous_modern = true;
                continue;
            }
            messages.push((modern, message));
        }
        let messages = messages.into_iter().map(|(_, message)| message).collect();
        Ok(transcript(summary.clone(), messages))
    }
}

fn codex_message(value: &Value) -> Option<ChatMessage> {
    let payload = value.get("payload")?;
    match value.get("type").and_then(Value::as_str)? {
        "event_msg" => {
            let role = match text_at(payload, "type")? {
                "user_message" => ChatRole::User,
                "agent_message" => ChatRole::Assistant,
                _ => return None,
            };
            message(role, text_at(payload, "message")?.trim().to_owned())
        }
        "response_item" if text_at(payload, "type") == Some("message") => {
            let role = match text_at(payload, "role")? {
                "user" => ChatRole::User,
                "assistant" => ChatRole::Assistant,
                _ => return None,
            };
            if role == ChatRole::User
                && let Some(kinds) = payload
                    .pointer("/internal_chat_message_metadata_passthrough/content_item_kinds")
                    .and_then(Value::as_array)
                && !kinds.iter().any(|kind| kind.as_str() == Some("user.text"))
            {
                return None;
            }
            let text = payload
                .get("content")?
                .as_array()?
                .iter()
                .filter(|part| matches!(text_at(part, "type"), Some("input_text" | "output_text")))
                .filter_map(|part| text_at(part, "text"))
                .collect::<Vec<_>>()
                .join("\n");
            // Older stores lack the metadata that distinguishes injected context.
            if role == ChatRole::User
                && [
                    "# AGENTS.md instructions",
                    "<environment_context>",
                    "<permissions instructions>",
                    "<turn_aborted>",
                ]
                .iter()
                .any(|prefix| text.trim_start().starts_with(prefix))
            {
                return None;
            }
            message(role, text.trim().to_owned())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_native_thread_is_found_beyond_the_recent_picker_limit() {
        let temp = tempfile::tempdir().unwrap();
        let date = temp.path().join("2026/10/08");
        std::fs::create_dir_all(&date).unwrap();
        let rollout = |id: &str| {
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"/synthetic\"}}}}\n{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"user_message\",\"message\":\"the old conversation\"}}}}\n"
            )
        };
        let old = date.join("rollout-2026-10-08T01-00-00-old-native.jsonl");
        std::fs::write(&old, rollout("old-native")).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
            .unwrap();
        for index in 0..55 {
            let id = format!("new-{index}");
            std::fs::write(
                date.join(format!("rollout-2026-10-08T02-00-00-{id}.jsonl")),
                rollout(&id),
            )
            .unwrap();
        }
        let reader = CodexHistory::new(temp.path().to_path_buf());
        assert!(
            !reader
                .list(&HistoryScope::Anywhere, 50)
                .unwrap()
                .iter()
                .any(|chat| chat.native_id == "old-native")
        );
        let found = reader.find("old-native").unwrap().unwrap();
        assert_eq!(
            reader.load(&found).unwrap().messages[0].text,
            "the old conversation"
        );
        assert!(reader.find("../outside").unwrap().is_none());
    }
}
