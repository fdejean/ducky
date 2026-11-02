//! `vibe -p --output streaming`.
//!
//! Vibe speaks OpenAI chat messages rather than a bespoke event protocol: each
//! line is a message with a `role`. There is no `type` field at all, which is
//! why the old pointer-guessing display tipped Vibe's entire system prompt into
//! the transcript — `/content` matched it. Only the assistant's turns are
//! conversation; `system`, `user` and `tool` messages are scaffolding.
//!
//! # No file edits
//!
//! This transcoder emits no [`RunEvent::FileEdited`], so a Vibe turn run through
//! this format contributes nothing to the diff viewer. Its `tool_calls` are
//! OpenAI-shaped and carry a `function.arguments` string, but what Vibe puts in
//! there for an edit is not something Ducky has seen — there is no captured run
//! of one, and the tests here never invoke a model.
//!
//! See [`docs/capturing-provider-edits.md`] for what to capture and what to do
//! with it. Writing this from the vendor's documentation is the mistake
//! [`super::codex_app_server`] documents: a payload that is nearly right fails
//! silently, and a nearly-right diff is worse than none.
//!
//! [`docs/capturing-provider-edits.md`]: https://github.com/fdejean/ducky/blob/master/docs/capturing-provider-edits.md

use super::Transcoder;
use crate::agent::event::{AgentPath, RunEvent, ToolOutcome};
use serde_json::Value;

pub struct Vibe;

impl Transcoder for Vibe {
    fn line(&mut self, line: &str, out: &mut Vec<RunEvent>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            // Vibe can also be configured to print for a human. That output is
            // the answer, so it is shown rather than discarded.
            if !line.trim().is_empty() {
                out.push(RunEvent::Text {
                    path: AgentPath::root(),
                    chunk: line.to_owned(),
                });
            }
            return;
        };
        let root = AgentPath::root();
        if let Some(session_id) = value
            .get("sessionId")
            .or_else(|| value.get("session_id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            out.push(RunEvent::Started {
                session_id: Some(session_id.to_owned()),
                model: None,
            });
        }
        if value.get("type").and_then(Value::as_str) == Some("reasoning") {
            if let Some(text) = value.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                out.push(RunEvent::Reasoning {
                    path: root,
                    chunk: text.to_owned(),
                });
            }
            return;
        }
        match value.get("role").and_then(Value::as_str) {
            Some("assistant") => {
                if let Some(text) = value.get("reasoning_content").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    out.push(RunEvent::Reasoning {
                        path: root.clone(),
                        chunk: text.to_owned(),
                    });
                }
                if let Some(text) = content_text(value.get("content"))
                    && !text.is_empty()
                {
                    out.push(RunEvent::Text {
                        path: root.clone(),
                        chunk: text,
                    });
                }
                for call in value
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .map(|calls| calls.iter())
                    .unwrap_or_default()
                {
                    let Some(id) = call.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let function = call.get("function");
                    let name = function
                        .and_then(|function| function.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool");
                    out.push(RunEvent::ToolStarted {
                        path: root.clone(),
                        call: id.to_owned(),
                        name: name.to_owned(),
                        summary: arguments_summary(function).unwrap_or_else(|| name.to_owned()),
                    });
                }
            }
            Some("tool") => {
                if let Some(call) = value.get("tool_call_id").and_then(Value::as_str) {
                    out.push(RunEvent::ToolFinished {
                        path: root,
                        call: call.to_owned(),
                        outcome: ToolOutcome::Ok,
                    });
                }
            }
            // The system prompt and the prompt Ducky just sent are not the
            // assistant speaking.
            _ => out.push(RunEvent::Note(line.to_owned())),
        }
    }
}

fn content_text(content: Option<&Value>) -> Option<String> {
    let content = content?;
    if let Some(text) = content.as_str() {
        return Some(text.to_owned());
    }
    let parts = content
        .as_array()?
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join(""))
}

/// Vibe passes tool arguments as a JSON string, so the subject has to be pulled
/// back out of it.
fn arguments_summary(function: Option<&Value>) -> Option<String> {
    let raw = function?.get("arguments")?;
    let parsed = match raw {
        Value::String(text) => serde_json::from_str::<Value>(text).ok()?,
        value => value.clone(),
    };
    ["file_path", "path", "command", "pattern", "query", "url"]
        .iter()
        .find_map(|key| parsed.get(*key).and_then(Value::as_str).map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{provider::ProviderId, transcode::transcode_all};

    const STREAM: &str = include_str!("../../tests/fixtures/streams/vibe_tool.jsonl");

    #[test]
    fn only_the_assistant_speaks() {
        let text = transcode_all(ProviderId::Mistral, STREAM)
            .into_iter()
            .filter_map(|event| match event {
                RunEvent::Text { chunk, .. } => Some(chunk),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(text, "`pick_provider`, `classify`");
    }

    #[test]
    fn the_read_it_performed_is_a_tool_call_that_completes() {
        let events = transcode_all(ProviderId::Mistral, STREAM);
        let started = events
            .iter()
            .find_map(|event| match event {
                RunEvent::ToolStarted {
                    call,
                    name,
                    summary,
                    ..
                } => Some((call.clone(), name.clone(), summary.clone())),
                _ => None,
            })
            .expect("vibe read the file");
        assert_eq!(started.1, "read");
        assert!(started.2.contains("router.py"), "{:?}", started.2);
        assert!(events.iter().any(|event| {
            matches!(event, RunEvent::ToolFinished { call, .. } if *call == started.0)
        }));
    }

    #[test]
    fn its_thinking_is_kept_apart_from_its_answer() {
        assert!(
            transcode_all(ProviderId::Mistral, STREAM)
                .iter()
                .any(|event| matches!(event, RunEvent::Reasoning { .. })),
            "vibe reports reasoning_content and it is not prose"
        );
    }

    /// Vibe printing for a human is a supported configuration, not a protocol
    /// error, so the answer still reaches the transcript.
    #[test]
    fn plain_text_output_is_still_shown() {
        let events = transcode_all(ProviderId::Mistral, "just a sentence\n");
        assert!(events.iter().any(
            |event| matches!(event, RunEvent::Text { chunk, .. } if chunk == "just a sentence")
        ));
    }

    #[test]
    fn unified_streaming_records_extract_only_assistant_text_blocks_and_reasoning() {
        let stream = [
            r#"{"sessionId":"vibe-unified","type":"message","role":"user","content":[{"type":"text","text":"User prompt must not echo"}]}"#,
            r#"{"sessionId":"vibe-unified","type":"reasoning","text":"Private reasoning"}"#,
            r#"{"sessionId":"vibe-unified","type":"message","role":"assistant","content":[{"type":"text","text":"QUACK"}]}"#,
        ]
        .join("\n");
        let events = transcode_all(ProviderId::Mistral, &stream);
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                RunEvent::Text { chunk, .. } => Some(chunk.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "QUACK");
        assert!(events.iter().any(|event| {
            matches!(event, RunEvent::Reasoning { chunk, .. } if chunk == "Private reasoning")
        }));
        assert!(events.iter().any(|event| {
            matches!(event, RunEvent::Started { session_id: Some(id), .. } if id == "vibe-unified")
        }));
    }
}
