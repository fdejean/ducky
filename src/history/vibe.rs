//! Mistral Vibe's native chat stores: legacy `meta.json` / `messages.jsonl`
//! sessions, and the unified harness's published projections and pooled chunks.

use super::{
    ChatMessage, ChatRole, ChatSummary, ChatTranscript, HistoryScope, ProviderHistory,
    SUMMARY_SCAN_LINES, directories, flag, join_text_blocks, json_lines, message, modified_at,
    newest_first, parse_time, text_at, title_or_placeholder, transcript,
};
use crate::provider::ProviderId;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs::{self},
    path::{Path, PathBuf},
};

/// Both legacy sessions and the unified harness store rooted beside them.
pub struct VibeHistory {
    root: PathBuf,
}

impl VibeHistory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn unified_directories(&self) -> Vec<PathBuf> {
        let root = self.root.join("unified");
        if fs::symlink_metadata(&root).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Vec::new();
        }
        directories(&root)
    }

    fn summarize(&self, directory: &Path, scope: &HistoryScope) -> Option<ChatSummary> {
        if fs::symlink_metadata(directory)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
        let meta_path = directory.join("meta.json");
        let meta = read_document(&meta_path, 65_536).ok()?;
        let working_directory = meta
            .pointer("/environment/working_directory")
            .and_then(Value::as_str)
            .map(PathBuf::from);
        if !scope.accepts(working_directory.as_deref()) {
            return None;
        }
        if !meta.get("parent_session_id").is_none_or(Value::is_null) {
            return None;
        }
        let messages = if directory.join("CURRENT").is_file() {
            let pointer = read_document(&directory.join("CURRENT"), 65_536).ok()?;
            let generation = text_at(&pointer, "generation")?;
            if text_at(&pointer, "store_format") != Some("mistral.vibe.unified-session-store/v1")
                || generation.len() != 16
                || !generation.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            directory.join("CURRENT")
        } else {
            directory.join("messages.jsonl")
        };
        if !messages.is_file() {
            return None;
        }
        let title = text_at(&meta, "title").map(str::to_owned).or_else(|| {
            json_lines(&messages, SUMMARY_SCAN_LINES)
                .filter_map(|value| vibe_message(&value))
                .find(|message| message.role == ChatRole::User)
                .map(|message| message.text)
        });
        let updated_at = text_at(&meta, "end_time")
            .or_else(|| text_at(&meta, "start_time"))
            .and_then(parse_time)
            .unwrap_or_else(|| modified_at(&messages));
        Some(ChatSummary {
            provider: ProviderId::Mistral,
            native_id: text_at(&meta, "session_id")?.to_owned(),
            title: title_or_placeholder(title),
            working_directory,
            updated_at: if messages.file_name().is_some_and(|name| name == "CURRENT") {
                updated_at.max(modified_at(&messages))
            } else {
                updated_at
            },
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
        sessions.extend(self.unified_directories());
        newest_first(&mut sessions);
        Ok(sessions
            .iter()
            .filter_map(|directory| self.summarize(directory, scope))
            .take(limit)
            .collect())
    }

    fn find(&self, native_id: &str) -> Result<Option<ChatSummary>> {
        if native_id.is_empty()
            || native_id.len() > 128
            || !native_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Ok(None);
        }
        let direct = self.root.join("unified").join(native_id);
        if let Some(summary) = self.summarize(&direct, &HistoryScope::Anywhere)
            && summary.native_id == native_id
        {
            return Ok(Some(summary));
        }
        let short = &native_id[..native_id.len().min(8)];
        // Legacy directory names end in the native ID's short form. Filter
        // paths before opening metadata; unrelated recent chats cost no reads.
        Ok(directories(&self.root)
            .into_iter()
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(short))
            })
            .filter_map(|path| self.summarize(&path, &HistoryScope::Anywhere))
            .find(|summary| summary.native_id == native_id))
    }

    fn load(&self, summary: &ChatSummary) -> Result<ChatTranscript> {
        if summary
            .source
            .file_name()
            .is_some_and(|name| name == "CURRENT")
        {
            return Ok(transcript(
                summary.clone(),
                unified_messages(&summary.source)?.0,
            ));
        }
        let messages = json_lines(&summary.source, usize::MAX)
            .filter_map(|value| vibe_message(&value))
            .collect::<Vec<_>>();
        // Vibe 2.26's native TUI bootstraps a unified session from legacy
        // history, then writes only the unified store. Adopt it only when its
        // complete imported prefix and recorded directory identify this chat.
        if !messages.is_empty() {
            let mut directories = self.unified_directories();
            newest_first(&mut directories);
            let mut matching = None;
            for directory in directories.iter().take(200) {
                let Some(candidate) = self.summarize(directory, &HistoryScope::Anywhere) else {
                    continue;
                };
                if candidate.working_directory != summary.working_directory
                    || !candidate
                        .source
                        .file_name()
                        .is_some_and(|name| name == "CURRENT")
                {
                    continue;
                }
                let Ok((updated, imported)) = unified_messages(&candidate.source) else {
                    continue;
                };
                if imported == messages.len() && updated.starts_with(&messages) {
                    // Forks can share an imported prefix. Report the ambiguity
                    // rather than claiming an unchanged legacy chat was synced.
                    ensure!(
                        matching.is_none(),
                        "Multiple migrated Vibe conversations match this legacy chat. Open /resume and choose the unified chat to continue."
                    );
                    matching = Some(transcript(candidate, updated));
                }
            }
            if let Some(updated) = matching {
                return Ok(updated);
            }
        }
        Ok(transcript(summary.clone(), messages))
    }
}

/// Read the atomically published projection, whose history may be pooled in
/// content-addressed chunks. Never inspect checkpoints: they include injected
/// instructions and tools rather than only the conversation the user saw.
fn unified_messages(pointer_path: &Path) -> Result<(Vec<ChatMessage>, usize)> {
    let directory = pointer_path.parent().context("unified session directory")?;
    ensure!(
        !fs::symlink_metadata(directory)?.file_type().is_symlink(),
        "linked Vibe session"
    );
    if let Some(pool) = directory.parent() {
        ensure!(
            !fs::symlink_metadata(pool)?.file_type().is_symlink(),
            "linked Vibe session pool"
        );
    }
    let pointer = read_document(pointer_path, 65_536)?;
    ensure!(
        text_at(&pointer, "store_format") == Some("mistral.vibe.unified-session-store/v1"),
        "unknown Vibe session store"
    );
    let generation = text_at(&pointer, "generation").context("missing Vibe generation")?;
    ensure!(
        generation.len() == 16 && generation.bytes().all(|byte| byte.is_ascii_digit()),
        "invalid Vibe generation"
    );
    ensure!(
        !fs::symlink_metadata(directory.join("generations"))?
            .file_type()
            .is_symlink(),
        "linked Vibe generation pool"
    );
    let generation_dir = directory.join("generations").join(generation);
    ensure!(
        !fs::symlink_metadata(&generation_dir)?
            .file_type()
            .is_symlink(),
        "linked Vibe generation"
    );
    let manifest = read_document(&generation_dir.join("manifest.json"), 65_536)?;
    let projection = read_document(
        &generation_dir.join("projection-state.json"),
        8 * 1024 * 1024,
    )?;
    let mut entries = projection
        .pointer("/snapshot/history/entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(chunks) = manifest
        .pointer("/projection_state/chunks")
        .and_then(Value::as_array)
    {
        // Installed Vibe's _attach_transcript requires an empty envelope:
        // chunks contain the entire ordered history, including its open tail.
        ensure!(
            entries.is_empty(),
            "nonempty pooled Vibe projection envelope"
        );
        ensure!(chunks.len() <= 1024, "too many Vibe history chunks");
        ensure!(
            !fs::symlink_metadata(directory.join("chunks"))?
                .file_type()
                .is_symlink(),
            "linked Vibe chunk pool"
        );
        let mut budget = 64 * 1024 * 1024;
        for chunk in chunks {
            let digest = chunk.as_str().context("invalid Vibe chunk digest")?;
            ensure!(
                digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "invalid Vibe chunk path"
            );
            let path = directory.join("chunks").join(format!("{digest}.json"));
            let length = usize::try_from(fs::metadata(&path)?.len())
                .context("oversized Vibe history chunk")?;
            ensure!(length <= budget, "Vibe history exceeds restore size limit");
            budget -= length;
            let chunk = read_document(&path, length)?;
            entries.extend(
                chunk
                    .as_array()
                    .context("invalid Vibe history chunk")?
                    .iter()
                    .cloned(),
            );
        }
    }
    let mut messages = Vec::new();
    let mut imported = 0;
    let mut importing = true;
    for entry in entries {
        if text_at(&entry, "type") != Some("message")
            || text_at(&entry, "generationStatus").is_some_and(|state| state != "completed")
            || entry
                .pointer("/outcome/type")
                .and_then(Value::as_str)
                .is_some_and(|state| state != "committed")
        {
            continue;
        }
        if let Some(message) = vibe_message(&entry) {
            if importing && text_at(&entry, "id").is_some_and(|id| id.starts_with("imported-")) {
                imported += 1;
            } else {
                importing = false;
            }
            messages.push(message);
        }
    }
    Ok((messages, imported))
}

fn read_document(path: &Path, maximum_bytes: usize) -> Result<Value> {
    use std::io::Read;
    ensure!(
        !fs::symlink_metadata(path)?.file_type().is_symlink(),
        "linked Vibe document"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(
            u64::try_from(maximum_bytes)
                .unwrap_or(u64::MAX)
                .saturating_add(1),
        )
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= maximum_bytes,
        "Vibe document exceeds restore size limit"
    );
    Ok(serde_json::from_slice(&bytes)?)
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(root: &Path) -> PathBuf {
        // Sanitized shapes from Vibe 2.26's unified store; no real session data.
        let fixture: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/history/vibe-unified.json"
        ))
        .unwrap();
        let directory = root.join("unified/unified-session");
        let generation = directory.join("generations/0000000000000017");
        fs::create_dir_all(&generation).unwrap();
        fs::create_dir_all(directory.join("chunks")).unwrap();
        for (name, key) in [("CURRENT", "pointer"), ("meta.json", "metadata")] {
            fs::write(
                directory.join(name),
                serde_json::to_string(&fixture[key]).unwrap(),
            )
            .unwrap();
        }
        for (name, key) in [
            ("manifest.json", "manifest"),
            ("projection-state.json", "projection"),
        ] {
            fs::write(
                generation.join(name),
                serde_json::to_string(&fixture[key]).unwrap(),
            )
            .unwrap();
        }
        fs::write(
            directory.join(
                "chunks/0000000000000000000000000000000000000000000000000000000000000000.json",
            ),
            serde_json::to_string(&fixture["chunk"]).unwrap(),
        )
        .unwrap();
        directory
    }

    #[test]
    fn unified_native_history_restores_only_completed_conversation() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let reader = VibeHistory::new(temp.path().to_path_buf());
        let chats = reader
            .list(&HistoryScope::Directory("/synthetic/project".into()), 10)
            .unwrap();
        assert_eq!(chats.len(), 1);
        let chat = reader.load(&chats[0]).unwrap();
        assert_eq!(chat.messages.len(), 4);
        assert_eq!(chat.messages[3].text, "SYNTHETIC-MARKER native answer");
        assert!(
            reader
                .list(&HistoryScope::Directory("/another/project".into()), 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn legacy_history_follows_only_its_complete_imported_prefix() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let legacy = temp.path().join("session-legacy");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("meta.json"), json!({"session_id":"legacy-session","environment":{"working_directory":"/synthetic/project"}}).to_string()).unwrap();
        fs::write(legacy.join("messages.jsonl"), "{\"role\":\"user\",\"content\":\"Remember SYNTHETIC-MARKER.\"}\n{\"role\":\"assistant\",\"content\":\"SYNTHETIC-MARKER\"}\n").unwrap();
        let reader = VibeHistory::new(temp.path().to_path_buf());
        let summary = reader.summarize(&legacy, &HistoryScope::Anywhere).unwrap();
        let chat = reader.load(&summary).unwrap();
        assert_eq!(chat.summary.native_id, "unified-session");
        assert_eq!(chat.messages.len(), 4);
        let duplicate = fixture(&temp.path().join("duplicate"));
        let fork = temp.path().join("unified/fork-session");
        fs::rename(duplicate, &fork).unwrap();
        let mut metadata: Value =
            serde_json::from_str(&fs::read_to_string(fork.join("meta.json")).unwrap()).unwrap();
        metadata["session_id"] = json!("fork-session");
        fs::write(fork.join("meta.json"), metadata.to_string()).unwrap();
        let error = reader.load(&summary).unwrap_err().to_string();
        assert!(error.contains("Multiple migrated Vibe conversations"));
        assert!(error.contains("/resume"));
        fs::remove_dir_all(fork).unwrap();
        fs::write(
            legacy.join("messages.jsonl"),
            "{\"role\":\"user\",\"content\":\"A different task\"}\n",
        )
        .unwrap();
        let chat = reader.load(&summary).unwrap();
        assert_eq!(
            chat.summary.native_id, "legacy-session",
            "another chat must not be silently substituted"
        );
    }

    #[test]
    fn malformed_unified_paths_cannot_escape_the_provider_store() {
        let temp = tempfile::tempdir().unwrap();
        let directory = fixture(temp.path());
        fs::write(directory.join("CURRENT"), json!({"store_format":"mistral.vibe.unified-session-store/v1","generation":"../../private"}).to_string()).unwrap();
        assert!(unified_messages(&directory.join("CURRENT")).is_err());
    }
    #[test]
    fn pooled_history_rejects_nonempty_inline_envelopes_and_oversized_documents() {
        let temp = tempfile::tempdir().unwrap();
        let directory = fixture(temp.path());
        let projection = directory.join("generations/0000000000000017/projection-state.json");
        fs::write(projection, json!({"snapshot":{"history":{"entries":[{"type":"message","role":"user","content":"out of order"}]}}}).to_string()).unwrap();
        assert!(unified_messages(&directory.join("CURRENT")).is_err());
        assert!(read_document(&directory.join("CURRENT"), 10).is_err());
    }

    #[test]
    fn malformed_and_subagent_stores_are_skipped_without_hiding_valid_chats() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        for (name, contents) in [
            ("malformed", "{"),
            (
                "child",
                r#"{"session_id":"child","parent_session_id":"unified-session"}"#,
            ),
        ] {
            let directory = temp.path().join("unified").join(name);
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join("meta.json"), contents).unwrap();
            fs::write(directory.join("CURRENT"), "{}").unwrap();
        }
        let reader = VibeHistory::new(temp.path().to_path_buf());
        assert_eq!(reader.list(&HistoryScope::Anywhere, 10).unwrap().len(), 1);
    }

    #[test]
    fn pooled_chunks_restore_in_manifest_order() {
        let temp = tempfile::tempdir().unwrap();
        let directory = fixture(temp.path());
        let digest = "1111111111111111111111111111111111111111111111111111111111111111";
        fs::write(
            directory.join("chunks").join(format!("{digest}.json")),
            json!([{"type":"message","role":"user","id":"later","content":"later turn"}])
                .to_string(),
        )
        .unwrap();
        let manifest = directory.join("generations/0000000000000017/manifest.json");
        fs::write(manifest, json!({"projection_state":{"chunks":["0000000000000000000000000000000000000000000000000000000000000000",digest]}}).to_string()).unwrap();
        let (messages, imported) = unified_messages(&directory.join("CURRENT")).unwrap();
        assert_eq!(messages.last().unwrap().text, "later turn");
        assert_eq!(imported, 2);
    }
    #[cfg(unix)]
    #[test]
    fn linked_chunk_artifacts_cannot_read_outside_the_session() {
        let temp = tempfile::tempdir().unwrap();
        let directory = fixture(temp.path());
        let chunk = directory
            .join("chunks/0000000000000000000000000000000000000000000000000000000000000000.json");
        let outside = temp.path().join("outside.json");
        fs::write(&outside, "[]").unwrap();
        fs::remove_file(&chunk).unwrap();
        std::os::unix::fs::symlink(outside, chunk).unwrap();
        assert!(unified_messages(&directory.join("CURRENT")).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn linked_unified_pools_are_not_scanned() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let reader = VibeHistory::new(temp.path().to_path_buf());
        let summary = reader.list(&HistoryScope::Anywhere, 10).unwrap().remove(0);
        let pool = temp.path().join("unified");
        let outside = temp.path().join("outside-pool");
        fs::rename(&pool, &outside).unwrap();
        std::os::unix::fs::symlink(outside, pool).unwrap();
        assert!(reader.list(&HistoryScope::Anywhere, 10).unwrap().is_empty());
        assert!(reader.load(&summary).is_err());
    }
    #[test]
    fn exact_active_lookup_ignores_recent_picker_limits() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join("session_20200101_old-acti");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("meta.json"), json!({"session_id":"old-active","environment":{"working_directory":"/synthetic/project"}}).to_string()).unwrap();
        fs::write(
            old.join("messages.jsonl"),
            "{\"role\":\"user\",\"content\":\"old question\"}\n",
        )
        .unwrap();
        for number in 0..210 {
            let newer = temp.path().join(format!("session_newer_{number:08}"));
            fs::create_dir_all(&newer).unwrap();
            fs::write(
                newer.join("meta.json"),
                json!({"session_id":format!("newer-{number}")}).to_string(),
            )
            .unwrap();
            fs::write(newer.join("messages.jsonl"), "").unwrap();
        }
        let index =
            super::super::HistoryIndex::new(vec![Box::new(VibeHistory::new(temp.path().into()))]);
        let summary = index
            .find(ProviderId::Mistral, "old-active")
            .unwrap()
            .unwrap();
        assert_eq!(summary.source, old.join("messages.jsonl"));
        assert!(
            index
                .find(ProviderId::Mistral, "../../outside")
                .unwrap()
                .is_none()
        );
    }
}
