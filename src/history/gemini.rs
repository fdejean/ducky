//! Gemini CLI's chat store: one JSON document per chat, under a SHA-256 hash of
//! the project directory.

use super::{
    ChatMessage, ChatRole, ChatSummary, ChatTranscript, HistoryScope, ProviderHistory, directories,
    files_with_extension, message, modified_at, newest_first, parse_time, text_at,
    title_or_placeholder, transcript,
};
use crate::provider::ProviderId;
use anyhow::{Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self},
    path::{Path, PathBuf},
};

/// Gemini CLI: one JSON document per chat, under a SHA-256 hash of the project
/// directory.
pub struct GeminiHistory {
    root: PathBuf,
}

impl GeminiHistory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub(super) fn project_hash(directory: &Path) -> String {
        let mut hasher = Sha256::new();
        hasher.update(directory.to_string_lossy().as_bytes());
        format!("{:x}", hasher.finalize())
    }

    fn chat_directories(&self, scope: &HistoryScope) -> Vec<PathBuf> {
        match scope {
            HistoryScope::Directory(directory) => {
                vec![self.root.join(Self::project_hash(directory)).join("chats")]
            }
            HistoryScope::Anywhere => directories(&self.root)
                .into_iter()
                .map(|project| project.join("chats"))
                .collect(),
        }
    }

    /// A chat file records its project hash but never the directory itself, so
    /// the directory is recovered from the scope that matched it.
    fn summarize(&self, path: &Path, scope: &HistoryScope) -> Option<ChatSummary> {
        let document: Value = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
        let native_id = text_at(&document, "sessionId")?.to_owned();
        let title = document
            .get("messages")
            .and_then(Value::as_array)
            .and_then(|messages| {
                messages
                    .iter()
                    .filter_map(gemini_message)
                    .find(|message| message.role == ChatRole::User)
            })
            .map(|message| message.text);
        Some(ChatSummary {
            provider: ProviderId::Gemini,
            native_id,
            title: title_or_placeholder(title),
            working_directory: match scope {
                HistoryScope::Directory(directory) => Some(directory.clone()),
                HistoryScope::Anywhere => None,
            },
            updated_at: text_at(&document, "lastUpdated")
                .and_then(parse_time)
                .unwrap_or_else(|| modified_at(path)),
            source: path.to_path_buf(),
        })
    }
}

impl ProviderHistory for GeminiHistory {
    fn provider(&self) -> ProviderId {
        ProviderId::Gemini
    }

    fn list(&self, scope: &HistoryScope, limit: usize) -> Result<Vec<ChatSummary>> {
        let mut files = self
            .chat_directories(scope)
            .iter()
            .flat_map(|directory| files_with_extension(directory, "json"))
            .collect::<Vec<_>>();
        newest_first(&mut files);
        Ok(files
            .iter()
            .filter_map(|path| self.summarize(path, scope))
            .take(limit)
            .collect())
    }

    fn load(&self, summary: &ChatSummary) -> Result<ChatTranscript> {
        let document: Value = serde_json::from_str(
            &fs::read_to_string(&summary.source)
                .with_context(|| format!("reading {}", summary.source.display()))?,
        )
        .with_context(|| format!("parsing {}", summary.source.display()))?;
        let messages = document
            .get("messages")
            .and_then(Value::as_array)
            .map(|messages| messages.iter().filter_map(gemini_message).collect())
            .unwrap_or_default();
        Ok(transcript(summary.clone(), messages))
    }
}

fn gemini_message(value: &Value) -> Option<ChatMessage> {
    let role = match value.get("type").and_then(Value::as_str)? {
        "user" => ChatRole::User,
        "gemini" => ChatRole::Assistant,
        _ => return None,
    };
    let text = text_at(value, "content")?.trim().to_owned();
    message(role, text)
}
