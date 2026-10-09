//! Discovery and parsing of provider-native chat history.
//!
//! Every supported CLI already persists its own conversations on disk, so Ducky
//! restores a chat by reading the provider's store rather than keeping a second
//! copy of the transcript. That means a chat started outside Ducky is just as
//! restorable as one Ducky created, and a chat resumed here stays the same
//! conversation for the provider's own `--resume`.
//!
//! Each reader is a pure filesystem parser rooted at an injectable directory:
//! no process is launched, no network access happens, and provider output is
//! treated as an evolving external format. Unknown fields are ignored, and a
//! malformed record is skipped rather than failing the surrounding chat.

pub mod claude;
pub mod codex;
pub mod cursor;
pub mod opencode;
pub mod vibe;

pub use claude::ClaudeHistory;
pub use codex::CodexHistory;
pub use cursor::CursorHistory;
pub use opencode::OpenCodeHistory;
pub use vibe::VibeHistory;

use crate::provider::ProviderId;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};

/// The preamble Ducky puts in front of a replayed transcript when it continues a
/// conversation through a provider that is not resuming its own session. It is
/// public so the composer builds exactly the prompt the readers below strip.
pub const TRANSCRIPT_PREAMBLE: &str =
    "Continue this provider-independent conversation. Do not mention this transcript wrapper.";

/// Lines scanned per chat while building a summary. A provider transcript can
/// grow to tens of megabytes; a listing only needs the head of the file.
pub(super) const SUMMARY_SCAN_LINES: usize = 400;
/// Upper bound on the transcript restored into the Ducky view.
pub(super) const TRANSCRIPT_MESSAGE_LIMIT: usize = 400;
pub(super) const TITLE_WIDTH: usize = 72;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub text: String,
}

/// A restorable conversation held by a provider CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSummary {
    pub provider: ProviderId,
    /// Provider-native session/thread identifier, as accepted by its `--resume`.
    pub native_id: String,
    pub title: String,
    pub working_directory: Option<PathBuf>,
    pub updated_at: DateTime<Utc>,
    /// File backing the chat, so loading never rescans the provider store.
    pub source: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatTranscript {
    pub summary: ChatSummary,
    pub messages: Vec<ChatMessage>,
    /// Set when the provider stored more turns than Ducky restores.
    pub truncated: bool,
}

/// Which conversations a listing covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryScope {
    /// Only chats a provider recorded against this working directory.
    Directory(PathBuf),
    /// Every chat the provider kept, regardless of directory.
    Anywhere,
}

impl HistoryScope {
    fn accepts(&self, directory: Option<&Path>) -> bool {
        match self {
            Self::Anywhere => true,
            Self::Directory(wanted) => directory.is_some_and(|actual| actual == wanted),
        }
    }
}

/// One provider's on-disk conversation store.
pub trait ProviderHistory: Send + Sync {
    fn provider(&self) -> ProviderId;
    fn list(&self, scope: &HistoryScope, limit: usize) -> Result<Vec<ChatSummary>>;
    fn load(&self, summary: &ChatSummary) -> Result<ChatTranscript>;
    /// Resolve an exact active session independently of recent-picker limits.
    fn find(&self, native_id: &str) -> Result<Option<ChatSummary>> {
        Ok(self
            .list(&HistoryScope::Anywhere, usize::MAX)?
            .into_iter()
            .find(|chat| chat.native_id == native_id))
    }
}

/// The provider stores merged into a single, time-ordered history.
pub struct HistoryIndex {
    readers: Vec<Box<dyn ProviderHistory>>,
}

impl HistoryIndex {
    /// Readers rooted at the locations the installed CLIs use by default.
    pub fn from_home() -> Self {
        let home = dirs::home_dir();
        // OpenCode follows XDG_DATA_HOME, as reported by `opencode debug paths`.
        let opencode_database = dirs::data_dir().and_then(|data| {
            let configured = std::env::var_os("OPENCODE_DB").map(PathBuf::from);
            if configured.as_deref() == Some(Path::new(":memory:")) {
                return None;
            }
            Some(
                data.join("opencode")
                    .join(configured.unwrap_or_else(|| "opencode.db".into())),
            )
        });
        let cursor_root = std::env::var_os("CURSOR_CONFIG_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|value| !value.is_empty())
                    .map(|root| PathBuf::from(root).join("cursor"))
            })
            .or_else(|| home.as_ref().map(|home| home.join(".cursor")));
        let mut readers: Vec<Box<dyn ProviderHistory>> = Vec::new();
        if let Some(home) = home.as_ref() {
            readers.push(Box::new(ClaudeHistory::new(
                home.join(".claude").join("projects"),
            )));
            readers.push(Box::new(CodexHistory::new(
                home.join(".codex").join("sessions"),
            )));
        }
        let vibe_home = std::env::var_os("VIBE_HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(|home| home.join(".vibe")));
        if let Some(vibe_home) = vibe_home {
            readers.push(Box::new(VibeHistory::new(vibe_home.join("logs/session"))));
        }
        if let Some(database) = opencode_database {
            readers.push(Box::new(OpenCodeHistory::new(database)));
        }
        if let Some(root) = cursor_root {
            readers.push(Box::new(CursorHistory::new(root)));
        }
        Self { readers }
    }

    pub fn new(readers: Vec<Box<dyn ProviderHistory>>) -> Self {
        Self { readers }
    }

    /// Chats from every provider, newest first. A provider whose store is
    /// missing or unreadable contributes nothing instead of failing the listing.
    pub fn list(&self, scope: &HistoryScope, limit_per_provider: usize) -> Vec<ChatSummary> {
        let mut chats = self
            .readers
            .iter()
            .filter_map(|reader| reader.list(scope, limit_per_provider).ok())
            .flatten()
            .collect::<Vec<_>>();
        chats.sort_by_key(|chat| std::cmp::Reverse(chat.updated_at));
        chats
    }

    /// An exact session lookup dispatches only to its owner's store. Callers
    /// perform it off the UI thread; the picker limit never limits active sync.
    pub fn find(&self, provider: ProviderId, native_id: &str) -> Result<Option<ChatSummary>> {
        self.readers
            .iter()
            .find(|reader| reader.provider() == provider)
            .with_context(|| format!("no history reader for {provider}"))?
            .find(native_id)
    }

    pub fn load(&self, summary: &ChatSummary) -> Result<ChatTranscript> {
        self.readers
            .iter()
            .find(|reader| reader.provider() == summary.provider)
            .with_context(|| format!("no history reader for {}", summary.provider))?
            .load(summary)
    }
}

impl Default for HistoryIndex {
    fn default() -> Self {
        Self::from_home()
    }
}

pub(super) fn transcript(summary: ChatSummary, mut messages: Vec<ChatMessage>) -> ChatTranscript {
    let truncated = messages.len() > TRANSCRIPT_MESSAGE_LIMIT;
    if truncated {
        // Keep the most recent turns: they are the context a resumed chat continues from.
        messages.drain(..messages.len() - TRANSCRIPT_MESSAGE_LIMIT);
    }
    ChatTranscript {
        summary,
        messages,
        truncated,
    }
}

/// Concatenate the text blocks of a structured content array, dropping tool
/// calls, tool results, images, and thinking blocks.
pub(super) fn join_text_blocks(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| text_at(block, "text"))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A turn, or `None` when nothing the user or the model said is left in it.
pub(super) fn message(role: ChatRole, text: String) -> Option<ChatMessage> {
    let text = match role {
        ChatRole::User => unwrap_replayed_context(text),
        ChatRole::Assistant => text,
    };
    (!text.is_empty()).then_some(ChatMessage { role, text })
}

/// A prompt Ducky sent with replayed context holds the whole transcript, but the
/// user only typed the final `User:` line. Showing the wrapper would title a chat
/// with Ducky's own instructions rather than the question that was asked.
pub(super) fn unwrap_replayed_context(text: String) -> String {
    let Some(body) = text.trim_start().strip_prefix(TRANSCRIPT_PREAMBLE) else {
        return text;
    };
    body.rsplit_once("\nUser: ")
        .map_or(body, |(_, latest)| latest)
        .trim()
        .to_owned()
}

pub(super) fn text_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub(super) fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub(super) fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

pub(super) fn modified_at(path: &Path) -> DateTime<Utc> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .map_or_else(
            |_| DateTime::<Utc>::from(SystemTime::UNIX_EPOCH),
            Into::into,
        )
}

/// Stream a JSONL file, skipping records that do not parse. A provider may write
/// a partial final line while the chat is still open.
pub(super) fn json_lines(path: &Path, limit: usize) -> impl Iterator<Item = Value> {
    // Tool results can contain an entire repository or an unfinished giant line.
    // They are not restored prose, and must not allocate arbitrary amounts of memory.
    bounded_json_lines(path, limit, 8 * 1024 * 1024)
}

fn bounded_json_lines(
    path: &Path,
    mut remaining: usize,
    record_bytes: usize,
) -> impl Iterator<Item = Value> {
    let mut reader = File::open(path).ok().map(BufReader::new);
    std::iter::from_fn(move || {
        let reader = reader.as_mut()?;
        while remaining > 0 {
            remaining -= 1;
            let mut line = Vec::new();
            let read = Read::by_ref(reader)
                .take(record_bytes.saturating_add(1) as u64)
                .read_until(b'\n', &mut line)
                .ok()?;
            if read == 0 {
                return None;
            }
            if line.len() > record_bytes {
                if line.last() != Some(&b'\n') {
                    reader.skip_until(b'\n').ok()?;
                }
                continue;
            }
            if let Ok(value) = serde_json::from_slice(&line) {
                return Some(value);
            }
        }
        None
    })
}

pub(super) fn directories(root: &Path) -> Vec<PathBuf> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

pub(super) fn files_with_extension(directory: &Path, extension: &str) -> Vec<PathBuf> {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|found| found == extension))
        .collect()
}

pub(super) fn files_with_extension_recursive(
    root: &Path,
    extension: &str,
    depth: usize,
) -> Vec<PathBuf> {
    if depth == 0 {
        return Vec::new();
    }
    let mut files = files_with_extension(root, extension);
    for directory in directories(root) {
        files.extend(files_with_extension_recursive(
            &directory,
            extension,
            depth - 1,
        ));
    }
    files
}

pub(super) fn newest_first(paths: &mut [PathBuf]) {
    paths.sort_by_key(|path| std::cmp::Reverse(modified_at(path)));
}

pub(super) fn title_or_placeholder(title: Option<String>) -> String {
    title.map_or_else(
        || "(no user message)".to_owned(),
        |title| summarize_title(&title, TITLE_WIDTH),
    )
}

/// Collapse a prompt to a single line, clipped on a character boundary.
fn summarize_title(text: &str, width: usize) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= width {
        return single_line;
    }
    single_line
        .chars()
        .take(width.saturating_sub(1))
        .collect::<String>()
        .trim_end()
        .to_owned()
        + "…"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut file = File::create(path).unwrap();
        file.write_all(contents.as_bytes()).unwrap();
    }

    fn scope(directory: &str) -> HistoryScope {
        HistoryScope::Directory(PathBuf::from(directory))
    }

    #[test]
    fn oversized_jsonl_records_do_not_hide_later_chat_messages() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rollout.jsonl");
        fs::write(
            &path,
            format!("{}\n{{\"text\":\"later\"}}\n", "x".repeat(128)),
        )
        .unwrap();
        let records = bounded_json_lines(&path, 10, 32).collect::<Vec<_>>();
        assert_eq!(records, [serde_json::json!({"text": "later"})]);
        assert!(bounded_json_lines(&path, 1, 32).next().is_none());
        // A missing newline at EOF is bounded too and is ignored.
        fs::write(&path, "x".repeat(128)).unwrap();
        assert!(bounded_json_lines(&path, 10, 32).next().is_none());
    }

    #[test]
    fn reads_a_claude_chat_and_skips_tool_and_sidechain_records() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("projects");
        write(
            &root.join("-work-app/9f1.jsonl"),
            &[
                r#"{"type":"mode","mode":"default"}"#,
                r#"{"type":"user","sessionId":"9f1","cwd":"/work/app","message":{"role":"user","content":"Add pagination"}}"#,
                r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-4-8","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"Paginating now"},{"type":"tool_use","name":"Edit"}]}}"#,
                r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ok"}]}}"#,
                r#"{"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":[{"type":"text","text":"sub-agent chatter"}]}}"#,
                "{ truncated line while the chat is still open",
            ]
            .join("\n"),
        );
        let history = ClaudeHistory::new(root);

        let chats = history.list(&scope("/work/app"), 10).unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].native_id, "9f1");
        assert_eq!(chats[0].title, "Add pagination");
        assert_eq!(
            chats[0].working_directory.as_deref(),
            Some(Path::new("/work/app"))
        );

        let transcript = history.load(&chats[0]).unwrap();
        assert_eq!(
            transcript.messages,
            vec![
                ChatMessage {
                    role: ChatRole::User,
                    text: "Add pagination".into()
                },
                ChatMessage {
                    role: ChatRole::Assistant,
                    text: "Paginating now".into()
                },
            ]
        );
        assert!(!transcript.truncated);
    }

    #[test]
    fn claude_local_slash_commands_are_not_conversation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("projects");
        write(
            &root.join("-work-app/cmd.jsonl"),
            &[
                r#"{"type":"user","cwd":"/work/app","message":{"role":"user","content":"<command-name>/model</command-name>\n<command-args></command-args>"}}"#,
                r#"{"type":"user","cwd":"/work/app","message":{"role":"user","content":"<local-command-stdout>Kept model as Opus</local-command-stdout>"}}"#,
                r#"{"type":"user","cwd":"/work/app","message":{"role":"user","content":"Now add pagination"}}"#,
            ]
            .join("\n"),
        );
        let history = ClaudeHistory::new(root);

        let chats = history.list(&scope("/work/app"), 10).unwrap();

        assert_eq!(
            chats[0].title, "Now add pagination",
            "a local command is not the subject of the chat"
        );
        assert_eq!(history.load(&chats[0]).unwrap().messages.len(), 1);
    }

    #[test]
    fn a_chat_ducky_continued_is_titled_by_what_the_user_typed() {
        let prompt = format!(
            "{TRANSCRIPT_PREAMBLE}\n\nUser: first question\nAssistant: an answer\nUser: what changed?"
        );
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("projects");
        write(
            &root.join("-work-app/wrapped.jsonl"),
            &serde_json::json!({
                "type": "user",
                "cwd": "/work/app",
                "message": {"role": "user", "content": prompt},
            })
            .to_string(),
        );
        let history = ClaudeHistory::new(root);

        let chats = history.list(&scope("/work/app"), 10).unwrap();

        assert_eq!(
            chats[0].title, "what changed?",
            "Ducky's replayed transcript is a wrapper, not the user's message"
        );
        assert_eq!(
            history.load(&chats[0]).unwrap().messages[0].text,
            "what changed?"
        );
    }

    #[test]
    fn claude_scope_trusts_the_recorded_directory_over_the_slug() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("projects");
        // `/work/app` and `/work-app` collapse to the same slug directory.
        write(
            &root.join("-work-app/other.jsonl"),
            r#"{"type":"user","cwd":"/work-app","message":{"role":"user","content":"different project"}}"#,
        );
        let history = ClaudeHistory::new(root);

        assert!(history.list(&scope("/work/app"), 10).unwrap().is_empty());
        assert_eq!(history.list(&scope("/work-app"), 10).unwrap().len(), 1);
        assert_eq!(
            history.list(&HistoryScope::Anywhere, 10).unwrap().len(),
            1,
            "an unscoped listing keeps chats from every directory"
        );
    }

    #[test]
    fn reads_a_codex_thread_and_ignores_subagent_rollouts() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sessions");
        write(
            &root.join("2026/07/13/rollout-main.jsonl"),
            &[
                r#"{"type":"session_meta","payload":{"id":"019f-thread","session_id":"019f-thread","cwd":"/work/app","cli_version":"0.144.1"}}"#,
                r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
                r#"{"type":"event_msg","payload":{"type":"user_message","message":"Fix the parser"}}"#,
                r#"{"type":"event_msg","payload":{"type":"agent_message","message":"Parser fixed"}}"#,
                r#"{"type":"event_msg","payload":{"type":"token_count","info":{}}}"#,
            ]
            .join("\n"),
        );
        write(
            &root.join("2026/07/13/rollout-sub.jsonl"),
            &[
                r#"{"type":"session_meta","payload":{"id":"019f-sub","cwd":"/work/app","source":{"subagent":{"thread_spawn":{"parent_thread_id":"019f-thread"}}}}}"#,
                r#"{"type":"event_msg","payload":{"type":"user_message","message":"sub-agent task"}}"#,
            ]
            .join("\n"),
        );
        let history = CodexHistory::new(root);

        let chats = history.list(&scope("/work/app"), 10).unwrap();
        assert_eq!(chats.len(), 1, "the sub-agent rollout is not a user chat");
        assert_eq!(chats[0].native_id, "019f-thread");
        assert_eq!(chats[0].title, "Fix the parser");

        let transcript = history.load(&chats[0]).unwrap();
        assert_eq!(transcript.messages.len(), 2);
        assert_eq!(transcript.messages[1].text, "Parser fixed");
    }

    #[test]
    fn modern_codex_rollouts_restore_native_turns_without_context_or_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("rollout.jsonl");
        write(&path, &[
            r#"{"type":"session_meta","payload":{"id":"modern-thread","cwd":"/work/app"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"internal"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","internal_chat_message_metadata_passthrough":{"content_item_kinds":["environments.environment_context"]},"content":[{"type":"input_text","text":"injected context"}]}}"#,
            r##"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /work/app"}]}}"##,
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"Remember MARK-42"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","internal_chat_message_metadata_passthrough":{"content_item_kinds":["user.text"]},"content":[{"type":"input_text","text":"Remember MARK-42"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"MARK-42"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"MARK-42"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"What marker?"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"MARK-42"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","output":"ignored tool"}}"#,
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"Again?"}}"#,
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"MARK-42"}}"#,
        ].join("\n"));
        let history = CodexHistory::new(temp.path().to_owned());
        let chats = history.list(&scope("/work/app"), 10).unwrap();
        assert_eq!(chats[0].title, "Remember MARK-42");
        let transcript = history.load(&chats[0]).unwrap();
        assert_eq!(
            transcript
                .messages
                .iter()
                .map(|m| m.text.as_str())
                .collect::<Vec<_>>(),
            [
                "Remember MARK-42",
                "MARK-42",
                "What marker?",
                "MARK-42",
                "Again?",
                "MARK-42"
            ]
        );
    }

    #[test]
    fn reads_a_vibe_session_and_skips_injected_turns() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let session = root.join("session_20260713_120000_6310b747");
        write(
            &session.join("meta.json"),
            r#"{
                "session_id": "6310b747-b7fc",
                "title": "Check the network",
                "start_time": "2026-07-13T05:51:37.834338+00:00",
                "end_time": "2026-07-13T07:19:57.777102+00:00",
                "environment": {"working_directory": "/work/app"}
            }"#,
        );
        write(
            &session.join("messages.jsonl"),
            &[
                r#"{"role":"user","content":"How do I list devices?","injected":false}"#,
                r#"{"role":"user","content":"<environment>...</environment>","injected":true}"#,
                r#"{"role":"assistant","content":"Use arp-scan"}"#,
                r#"{"role":"tool","content":"ignored"}"#,
            ]
            .join("\n"),
        );
        let history = VibeHistory::new(root);

        let chats = history.list(&scope("/work/app"), 10).unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].native_id, "6310b747-b7fc");
        assert_eq!(chats[0].title, "Check the network");

        let transcript = history.load(&chats[0]).unwrap();
        assert_eq!(transcript.messages.len(), 2);
        assert_eq!(transcript.messages[0].text, "How do I list devices?");
    }

    #[test]
    fn a_missing_or_malformed_store_yields_no_chats_instead_of_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("absent");
        assert!(
            ClaudeHistory::new(missing.clone())
                .list(&scope("/work/app"), 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            CodexHistory::new(missing.clone())
                .list(&HistoryScope::Anywhere, 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            VibeHistory::new(missing)
                .list(&HistoryScope::Anywhere, 10)
                .unwrap()
                .is_empty()
        );

        let broken = temp.path().join("broken");
        write(
            &broken.join("-work-app/x.jsonl"),
            "not json at all\n{\"type\"",
        );
        assert!(
            ClaudeHistory::new(broken)
                .list(&scope("/work/app"), 10)
                .unwrap()
                .is_empty(),
            "a file with no readable records is not a chat"
        );
    }

    #[test]
    fn merges_providers_newest_first_and_loads_the_matching_reader() {
        let temp = tempfile::tempdir().unwrap();
        let claude_root = temp.path().join("claude");
        write(
            &claude_root.join("-work-app/aaa.jsonl"),
            r#"{"type":"user","cwd":"/work/app","message":{"role":"user","content":"older claude chat"}}"#,
        );
        let vibe_root = temp.path().join("vibe");
        write(
            &vibe_root.join("session_1/meta.json"),
            r#"{"session_id":"vibe-1","title":"newer vibe chat","end_time":"2030-01-01T00:00:00+00:00","environment":{"working_directory":"/work/app"}}"#,
        );
        write(
            &vibe_root.join("session_1/messages.jsonl"),
            r#"{"role":"assistant","content":"hello from vibe"}"#,
        );
        let index = HistoryIndex::new(vec![
            Box::new(ClaudeHistory::new(claude_root)),
            Box::new(VibeHistory::new(vibe_root)),
        ]);

        let chats = index.list(&scope("/work/app"), 10);
        assert_eq!(chats.len(), 2);
        assert_eq!(chats[0].provider, ProviderId::Mistral, "newest chat leads");
        assert_eq!(chats[1].provider, ProviderId::Claude);
        assert_eq!(
            index.load(&chats[0]).unwrap().messages[0].text,
            "hello from vibe"
        );
    }

    #[test]
    fn restores_only_the_most_recent_turns_of_a_very_long_chat() {
        let summary = ChatSummary {
            provider: ProviderId::Claude,
            native_id: "long".into(),
            title: "long".into(),
            working_directory: None,
            updated_at: Utc::now(),
            source: PathBuf::new(),
        };
        let messages = (0..TRANSCRIPT_MESSAGE_LIMIT + 5)
            .map(|index| ChatMessage {
                role: ChatRole::User,
                text: index.to_string(),
            })
            .collect();

        let transcript = transcript(summary, messages);
        assert!(transcript.truncated);
        assert_eq!(transcript.messages.len(), TRANSCRIPT_MESSAGE_LIMIT);
        assert_eq!(
            transcript.messages[0].text, "5",
            "the oldest turns are dropped"
        );
    }

    #[test]
    fn titles_collapse_whitespace_and_clip_on_character_boundaries() {
        assert_eq!(
            summarize_title("add\n  pagination\t now", 40),
            "add pagination now"
        );
        assert_eq!(summarize_title("🦆🦆🦆🦆", 3), "🦆🦆…");
        assert_eq!(title_or_placeholder(None), "(no user message)");
    }

    #[test]
    fn derives_provider_directory_keys() {
        assert_eq!(
            ClaudeHistory::project_slug(Path::new("/home/deno/coding/vibe/ducky")),
            "-home-deno-coding-vibe-ducky"
        );
    }
}
