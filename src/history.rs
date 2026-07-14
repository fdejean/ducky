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

use crate::provider::ProviderId;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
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
const SUMMARY_SCAN_LINES: usize = 400;
/// Upper bound on the transcript restored into the Ducky view.
const TRANSCRIPT_MESSAGE_LIMIT: usize = 400;
const TITLE_WIDTH: usize = 72;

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
}

/// The provider stores merged into a single, time-ordered history.
pub struct HistoryIndex {
    readers: Vec<Box<dyn ProviderHistory>>,
}

impl HistoryIndex {
    /// Readers rooted at the locations the installed CLIs use by default.
    pub fn from_home() -> Self {
        let home = dirs::home_dir();
        let mut readers: Vec<Box<dyn ProviderHistory>> = Vec::new();
        if let Some(home) = home.as_ref() {
            readers.push(Box::new(ClaudeHistory::new(
                home.join(".claude").join("projects"),
            )));
            readers.push(Box::new(CodexHistory::new(
                home.join(".codex").join("sessions"),
            )));
            readers.push(Box::new(GeminiHistory::new(home.join(".gemini/tmp"))));
        }
        let vibe_home = std::env::var_os("VIBE_HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(|home| home.join(".vibe")));
        if let Some(vibe_home) = vibe_home {
            readers.push(Box::new(VibeHistory::new(vibe_home.join("logs/session"))));
        }
        Self { readers }
    }

    pub fn new(readers: Vec<Box<dyn ProviderHistory>>) -> Self {
        Self { readers }
    }

    /// Chats from every provider, newest first. A provider whose store is
    /// missing or unreadable contributes nothing instead of failing the listing:
    /// a user without Gemini installed should still see their Claude chats.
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
    fn project_slug(directory: &Path) -> String {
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

/// Gemini CLI: one JSON document per chat, under a SHA-256 hash of the project
/// directory.
pub struct GeminiHistory {
    root: PathBuf,
}

impl GeminiHistory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn project_hash(directory: &Path) -> String {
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

fn transcript(summary: ChatSummary, mut messages: Vec<ChatMessage>) -> ChatTranscript {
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
fn join_text_blocks(blocks: &[Value]) -> String {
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
fn message(role: ChatRole, text: String) -> Option<ChatMessage> {
    let text = match role {
        ChatRole::User => unwrap_replayed_context(text),
        ChatRole::Assistant => text,
    };
    (!text.is_empty()).then_some(ChatMessage { role, text })
}

/// A prompt Ducky sent with replayed context holds the whole transcript, but the
/// user only typed the final `User:` line. Showing the wrapper would title a chat
/// with Ducky's own instructions rather than the question that was asked.
fn unwrap_replayed_context(text: String) -> String {
    let Some(body) = text.trim_start().strip_prefix(TRANSCRIPT_PREAMBLE) else {
        return text;
    };
    body.rsplit_once("\nUser: ")
        .map_or(body, |(_, latest)| latest)
        .trim()
        .to_owned()
}

fn text_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

fn modified_at(path: &Path) -> DateTime<Utc> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .map_or_else(
            |_| DateTime::<Utc>::from(SystemTime::UNIX_EPOCH),
            Into::into,
        )
}

/// Stream a JSONL file, skipping records that do not parse. A provider may write
/// a partial final line while the chat is still open.
fn json_lines(path: &Path, limit: usize) -> impl Iterator<Item = Value> {
    File::open(path)
        .ok()
        .map(BufReader::new)
        .into_iter()
        .flat_map(move |reader| reader.lines().take(limit))
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str(&line).ok())
}

fn directories(root: &Path) -> Vec<PathBuf> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

fn files_with_extension(directory: &Path, extension: &str) -> Vec<PathBuf> {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|found| found == extension))
        .collect()
}

fn files_with_extension_recursive(root: &Path, extension: &str, depth: usize) -> Vec<PathBuf> {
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

fn newest_first(paths: &mut [PathBuf]) {
    paths.sort_by_key(|path| std::cmp::Reverse(modified_at(path)));
}

fn title_or_placeholder(title: Option<String>) -> String {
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
    fn reads_a_gemini_chat_from_the_hashed_project_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let hash = GeminiHistory::project_hash(Path::new("/work/app"));
        write(
            &root.join(&hash).join("chats/session-2026-07-13.json"),
            r#"{
                "sessionId": "38e2773e",
                "lastUpdated": "2026-07-13T19:24:08.266Z",
                "messages": [
                    {"type": "user", "content": "Explain the router"},
                    {"type": "gemini", "content": "It scores providers"},
                    {"type": "tool", "content": "ignored"}
                ]
            }"#,
        );
        let history = GeminiHistory::new(root);

        let chats = history.list(&scope("/work/app"), 10).unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].native_id, "38e2773e");
        assert_eq!(chats[0].title, "Explain the router");
        assert_eq!(
            chats[0].updated_at.to_rfc3339(),
            "2026-07-13T19:24:08.266+00:00"
        );
        assert!(history.list(&scope("/other"), 10).unwrap().is_empty());

        let transcript = history.load(&chats[0]).unwrap();
        assert_eq!(transcript.messages.len(), 2);
        assert_eq!(transcript.messages[1].role, ChatRole::Assistant);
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
            GeminiHistory::new(missing.clone())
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
        assert_eq!(
            GeminiHistory::project_hash(Path::new("/home/deno")),
            "5e838237728048e1e1c245b2d5a57ca6c2e6dbaf484974fa430b40ce73dc6eea"
        );
    }
}
