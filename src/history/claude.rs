//! Claude Code's chat store: one JSONL file per session, under a slug of the
//! working directory.

use super::{
    ChatMessage, ChatRole, ChatSummary, ChatTranscript, HistoryScope, ProviderHistory,
    SUMMARY_SCAN_LINES, directories, files_with_extension, flag, join_text_blocks, json_lines,
    message, modified_at, newest_first, text_at, title_or_placeholder, transcript,
};
use crate::provider::ProviderId;
use anyhow::Result;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Claude Code: one JSONL file per session under a slug of the working directory.
pub struct ClaudeHistory {
    root: PathBuf,
}

impl ClaudeHistory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Claude names a project directory after its path with every character
    /// outside `[A-Za-z0-9]` replaced by `-`, so `/home/a/b` becomes `-home-a-b`.
    pub(super) fn project_slug(directory: &Path) -> String {
        directory
            .to_string_lossy()
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character
                } else {
                    '-'
                }
            })
            .collect()
    }

    fn project_directories(&self, scope: &HistoryScope) -> Vec<PathBuf> {
        match scope {
            HistoryScope::Directory(directory) => {
                vec![self.root.join(Self::project_slug(directory))]
            }
            HistoryScope::Anywhere => directories(&self.root),
        }
    }

    fn summarize(&self, path: &Path, scope: &HistoryScope) -> Option<ChatSummary> {
        let native_id = path.file_stem()?.to_string_lossy().into_owned();
        let mut title = None;
        let mut working_directory = None;
        for value in json_lines(path, SUMMARY_SCAN_LINES) {
            if working_directory.is_none()
                && let Some(cwd) = text_at(&value, "cwd")
            {
                working_directory = Some(PathBuf::from(cwd));
            }
            if title.is_none()
                && let Some(message) = claude_message(&value)
                && message.role == ChatRole::User
            {
                title = Some(message.text);
            }
            if title.is_some() && working_directory.is_some() {
                break;
            }
        }
        // The recorded `cwd` is authoritative; the slug is only a lookup hint and
        // is ambiguous, since `/a/b` and `/a-b` slugify identically.
        if !scope.accepts(working_directory.as_deref()) {
            return None;
        }
        Some(ChatSummary {
            provider: ProviderId::Claude,
            native_id,
            title: title_or_placeholder(title),
            working_directory,
            updated_at: modified_at(path),
            source: path.to_path_buf(),
        })
    }
}

impl ProviderHistory for ClaudeHistory {
    fn provider(&self) -> ProviderId {
        ProviderId::Claude
    }

    fn list(&self, scope: &HistoryScope, limit: usize) -> Result<Vec<ChatSummary>> {
        let mut files = self
            .project_directories(scope)
            .iter()
            .flat_map(|directory| files_with_extension(directory, "jsonl"))
            .collect::<Vec<_>>();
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
        // The picker is a recent subset. A live CLI can still belong to a
        // much older chat, whose exact filename can be resolved directly.
        for directory in self.project_directories(&HistoryScope::Anywhere) {
            let path = directory.join(format!("{native_id}.jsonl"));
            if path.is_file()
                && let Some(summary) = self.summarize(&path, &HistoryScope::Anywhere)
            {
                return Ok(Some(summary));
            }
        }
        Ok(None)
    }

    fn load(&self, summary: &ChatSummary) -> Result<ChatTranscript> {
        let messages = json_lines(&summary.source, usize::MAX)
            .filter_map(|value| claude_message(&value))
            .collect::<Vec<_>>();
        Ok(transcript(summary.clone(), messages))
    }
}

/// One Claude transcript line, or `None` when it carries no conversation text.
fn claude_message(value: &Value) -> Option<ChatMessage> {
    // Sidechains are sub-agent conversations, and meta lines are injected
    // context. Neither is part of the chat the user had.
    if flag(value, "isSidechain") || flag(value, "isMeta") {
        return None;
    }
    let role = match value.get("type").and_then(Value::as_str)? {
        "user" => ChatRole::User,
        "assistant" => ChatRole::Assistant,
        _ => return None,
    };
    let content = value.pointer("/message/content")?;
    let text = match content {
        Value::String(text) => text.trim().to_owned(),
        Value::Array(blocks) => join_text_blocks(blocks),
        _ => return None,
    };
    if is_local_command(&text) {
        return None;
    }
    message(role, text)
}

/// Claude records a local slash command and its output as user turns. They were
/// handled by the CLI, never sent to the model, so they are not part of the chat.
fn is_local_command(text: &str) -> bool {
    text.starts_with("<command-name>") || text.starts_with("<local-command-stdout>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_native_chat_is_found_beyond_the_recent_picker_limit() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let old = project.join("old-native.jsonl");
        std::fs::write(
            &old,
            r#"{"type":"user","cwd":"/synthetic","message":{"content":"the old conversation"}}"#,
        )
        .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
            .unwrap();
        for index in 0..55 {
            std::fs::write(
                project.join(format!("new-{index}.jsonl")),
                r#"{"type":"user","cwd":"/synthetic","message":{"content":"newer"}}"#,
            )
            .unwrap();
        }
        let reader = ClaudeHistory::new(temp.path().to_path_buf());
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
