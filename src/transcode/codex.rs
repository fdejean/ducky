//! `codex exec --json`.
//!
//! Codex narrates in whole items rather than tokens: `item.started` opens a tool
//! call and `item.completed` delivers the finished thing. It has no sub-agents,
//! so every event belongs to the root agent — but the moment it grows them, they
//! arrive here rather than in the UI.
//!
//! # No file edits
//!
//! This transcoder emits no [`RunEvent::FileEdited`], while
//! [`super::codex_app_server`] does — so **the same provider reports its changes
//! to the diff viewer in the TUI and not under `ducky run`**, because the two
//! are run through different transports (`provider::interactive::transport_for`).
//! That is an inconsistency in Ducky rather than in Codex.
//!
//! It is unfixed for the same reason as the others: nobody has captured what a
//! `file_change` item looks like here. The app-server's is camelCase
//! `fileChange` carrying `changes: [{path, kind, diff}]`, and this format's is
//! snake_case — but assuming the payloads match because the names nearly do is
//! precisely the bug [`super::codex_app_server`] was written to undo. This one
//! is the cheapest of the four to close: the contract is dumpable with
//! `codex app-server generate-json-schema`, and `codex exec --json` is a plain
//! pipe that can simply be captured.
//!
//! See [`docs/capturing-provider-edits.md`].
//!
//! [`docs/capturing-provider-edits.md`]: https://github.com/fdejean/ducky/blob/master/docs/capturing-provider-edits.md

use super::Transcoder;
use crate::{
    agent::event::{AgentPath, RunEvent, ToolOutcome},
    usage::UsageSample,
};
use serde_json::Value;

pub struct Codex;

impl Transcoder for Codex {
    fn line(&mut self, line: &str, out: &mut Vec<RunEvent>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            if !line.trim().is_empty() {
                out.push(RunEvent::Note(line.to_owned()));
            }
            return;
        };
        let root = AgentPath::root();
        match value.get("type").and_then(Value::as_str) {
            Some("thread.started") => out.push(RunEvent::Started {
                session_id: value
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                model: None,
            }),
            Some("item.started") => {
                let Some(item) = value.get("item") else {
                    return;
                };
                if let Some((call, name, summary)) = tool(item) {
                    out.push(RunEvent::ToolStarted {
                        path: root,
                        call,
                        name,
                        summary,
                    });
                }
            }
            Some("item.completed") => {
                let Some(item) = value.get("item") else {
                    return;
                };
                match item.get("type").and_then(Value::as_str) {
                    Some("agent_message") => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            out.push(RunEvent::Text {
                                path: root,
                                chunk: text.to_owned(),
                            });
                        }
                    }
                    Some("reasoning") => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            out.push(RunEvent::Reasoning {
                                path: root,
                                chunk: text.to_owned(),
                            });
                        }
                    }
                    _ => {
                        let Some((call, name, summary)) = tool(item) else {
                            return;
                        };
                        // A tool Codex finishes in one go was never announced as
                        // started, so open it here to keep the pair balanced.
                        if item.get("status").and_then(Value::as_str) == Some("completed")
                            && !matches!(
                                item.get("type").and_then(Value::as_str),
                                Some("command_execution")
                            )
                        {
                            out.push(RunEvent::ToolStarted {
                                path: root.clone(),
                                call: call.clone(),
                                name,
                                summary,
                            });
                        }
                        let failed = item
                            .get("exit_code")
                            .and_then(Value::as_i64)
                            .is_some_and(|code| code != 0)
                            || item.get("status").and_then(Value::as_str) == Some("failed");
                        out.push(RunEvent::ToolFinished {
                            path: root,
                            call,
                            outcome: if failed {
                                ToolOutcome::Failed
                            } else {
                                ToolOutcome::Ok
                            },
                        });
                    }
                }
            }
            Some("turn.completed") => {
                if let Some(usage) = value.get("usage") {
                    let field =
                        |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or_default();
                    out.push(RunEvent::Usage {
                        path: root,
                        sample: UsageSample {
                            input_tokens: field("input_tokens")
                                .saturating_sub(field("cached_input_tokens")),
                            output_tokens: field("output_tokens"),
                            cache_tokens: field("cached_input_tokens"),
                            ..UsageSample::default()
                        },
                    });
                }
            }
            _ => out.push(RunEvent::Note(line.to_owned())),
        }
    }
}

/// Codex's non-message items are all tool calls of one kind or another.
fn tool(item: &Value) -> Option<(String, String, String)> {
    let call = item.get("id").and_then(Value::as_str)?.to_owned();
    let name = item.get("type").and_then(Value::as_str)?;
    let summary = ["command", "path", "query", "server", "tool"]
        .iter()
        .find_map(|key| item.get(*key).and_then(Value::as_str))
        .unwrap_or(name)
        .to_owned();
    let name = match name {
        "command_execution" => "bash",
        "file_change" => "edit",
        "mcp_tool_call" => "mcp",
        "web_search" => "search",
        other => other,
    };
    Some((call, name.to_owned(), summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{provider::ProviderId, transcode::transcode_all};

    const STREAM: &str = include_str!("../../tests/fixtures/streams/codex_tool.jsonl");

    #[test]
    fn the_command_it_ran_is_a_tool_call_and_its_answer_is_prose() {
        let events = transcode_all(ProviderId::Codex, STREAM);

        let tools = events
            .iter()
            .filter_map(|event| match event {
                RunEvent::ToolStarted { name, summary, .. } => {
                    Some((name.clone(), summary.clone()))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].0, "bash");
        assert!(tools[0].1.contains("router.py"));

        assert!(events.iter().any(|event| matches!(
            event,
            RunEvent::ToolFinished { outcome, .. } if *outcome == ToolOutcome::Ok
        )));

        let text = events
            .iter()
            .filter_map(|event| match event {
                RunEvent::Text { chunk, .. } => Some(chunk.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert!(text.contains("pick_provider"));
        assert!(
            !text.contains("1:def pick_provider"),
            "the command's output is a tool result, not the assistant's answer"
        );
    }

    #[test]
    fn the_thread_id_is_the_resumable_session() {
        assert!(
            transcode_all(ProviderId::Codex, STREAM)
                .iter()
                .any(|event| {
                    matches!(event, RunEvent::Started { session_id, .. }
                if session_id.as_deref() == Some("019f5e1e-d83b-7f53-a8d3-2cd22dc424ab"))
                })
        );
    }

    #[test]
    fn tokens_are_reported_for_the_turn() {
        let sample = transcode_all(ProviderId::Codex, STREAM)
            .into_iter()
            .find_map(|event| match event {
                RunEvent::Usage { sample, .. } => Some(sample),
                _ => None,
            })
            .expect("codex reports usage when the turn completes");
        assert_eq!(sample.input_tokens, 7010);
        assert_eq!(sample.output_tokens, 143);
        assert_eq!(sample.cache_tokens, 19968);
    }
}
