//! Mistral Vibe's chat store: a directory per session holding `meta.json` and
//! `messages.jsonl`.

use super::{
    ChatMessage, ChatRole, ChatSummary, ChatTranscript, HistoryScope, ProviderHistory,
    SUMMARY_SCAN_LINES, directories, flag, join_text_blocks, json_lines, message, modified_at,
    newest_first, parse_time, text_at, title_or_placeholder, transcript,
};
use crate::provider::ProviderId;
use anyhow::Result;
use serde_json::Value;
use std::{
    fs::{self},
    path::{Path, PathBuf},
};

/// Mistral Vibe: a directory per session holding `meta.json` and `messages.jsonl`.
pub struct VibeHistory {
    root: PathBuf,
}

impl VibeHistory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn summarize(&self, directory: &Path, scope: &HistoryScope) -> Option<ChatSummary> {
        let meta_path = directory.join("meta.json");
        let meta: Value = serde_json::from_str(&fs::read_to_string(&meta_path).ok()?).ok()?;
        let working_directory = meta
            .pointer("/environment/working_directory")
            .and_then(Value::as_str)
            .map(PathBuf::from);
        if !scope.accepts(working_directory.as_deref()) {
            return None;
        }
        let messages = directory.join("messages.jsonl");
        let title = text_at(&meta, "title").map(str::to_owned).or_else(|| {
            json_lines(&messages, SUMMARY_SCAN_LINES)
                .filter_map(|value| vibe_message(&value))
                .find(|message| message.role == ChatRole::User)
                .map(|message| message.text)
        });
        Some(ChatSummary {
            provider: ProviderId::Mistral,
            native_id: text_at(&meta, "session_id")?.to_owned(),
            title: title_or_placeholder(title),
            working_directory,
            updated_at: text_at(&meta, "end_time")
                .or_else(|| text_at(&meta, "start_time"))
                .and_then(parse_time)
                .unwrap_or_else(|| modified_at(&messages)),
            source: messages,
        })
    }
}

impl ProviderHistory for VibeHistory {
    fn provider(&self) -> ProviderId {
        ProviderId::Mistral
    }

    fn list(&self, scope: &HistoryScope, limit: usize) -> Result<Vec<ChatSummary>> {
        let mut sessions = directories(&self.root);
        newest_first(&mut sessions);
        Ok(sessions
            .iter()
            .filter_map(|directory| self.summarize(directory, scope))
            .take(limit)
            .collect())
    }

    fn load(&self, summary: &ChatSummary) -> Result<ChatTranscript> {
        let messages = json_lines(&summary.source, usize::MAX)
            .filter_map(|value| vibe_message(&value))
            .collect::<Vec<_>>();
        Ok(transcript(summary.clone(), messages))
    }
}

fn vibe_message(value: &Value) -> Option<ChatMessage> {
    // Injected turns carry tool and environment context Vibe added itself.
    if flag(value, "injected") {
        return None;
    }
    let role = match value.get("role").and_then(Value::as_str)? {
        "user" => ChatRole::User,
        "assistant" => ChatRole::Assistant,
        _ => return None,
    };
    let content = value.get("content")?;
    let text = match content {
        Value::String(text) => text.trim().to_owned(),
        Value::Array(blocks) => join_text_blocks(blocks),
        _ => return None,
    };
    message(role, text)
}
