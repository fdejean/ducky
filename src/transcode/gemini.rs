//! `gemini -p --output-format stream-json`.
//!
//! Gemini streams the assistant's answer as a run of `message` chunks flagged
//! `delta`, which is as close to token-level streaming as any of the four CLIs
//! gets. It echoes the user's prompt back as a `message` with `role: user`; that
//! is the prompt, not the answer, and it is dropped.

use super::Transcoder;
use crate::{
    agent::event::{AgentPath, RunEvent, ToolOutcome},
    provider::ProviderId,
    provider::metadata::{ModelIdentity, friendly_model_name},
    usage::UsageSample,
};
use serde_json::Value;

pub struct Gemini;

impl Transcoder for Gemini {
    fn line(&mut self, line: &str, out: &mut Vec<RunEvent>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            if !line.trim().is_empty() {
                out.push(RunEvent::Note(line.to_owned()));
            }
            return;
        };
        let root = AgentPath::root();
        match value.get("type").and_then(Value::as_str) {
            Some("init") => out.push(RunEvent::Started {
                session_id: value
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                model: value
                    .get("model")
                    .and_then(Value::as_str)
                    .map(|id| ModelIdentity {
                        display_name: friendly_model_name(ProviderId::Gemini, id),
                        id: id.to_owned(),
                    }),
            }),
            Some("message") => {
                // Only the assistant's own words belong in the transcript.
                if value.get("role").and_then(Value::as_str) != Some("assistant") {
                    return;
                }
                if let Some(text) = value.get("content").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    out.push(RunEvent::Text {
                        path: root,
                        chunk: text.to_owned(),
                    });
                }
            }
            Some("tool_use") => {
                let Some(call) = value.get("tool_id").and_then(Value::as_str) else {
                    return;
                };
                let name = value
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                out.push(RunEvent::ToolStarted {
                    path: root,
                    call: call.to_owned(),
                    name: name.to_owned(),
                    summary: parameter_summary(value.get("parameters"))
                        .unwrap_or_else(|| name.to_owned()),
                });
            }
            Some("tool_result") => {
                let Some(call) = value.get("tool_id").and_then(Value::as_str) else {
                    return;
                };
                let failed = value.get("error").is_some()
                    || value.get("status").and_then(Value::as_str) == Some("error");
                out.push(RunEvent::ToolFinished {
                    path: root,
                    call: call.to_owned(),
                    outcome: if failed {
                        ToolOutcome::Failed
                    } else {
                        ToolOutcome::Ok
                    },
                });
            }
            Some("result") => {
                if let Some(stats) = value.get("stats") {
                    let field =
                        |key: &str| stats.get(key).and_then(Value::as_u64).unwrap_or_default();
                    out.push(RunEvent::Usage {
                        path: root,
                        sample: UsageSample {
                            input_tokens: field("input_tokens"),
                            output_tokens: field("output_tokens"),
                            ..UsageSample::default()
                        },
                    });
                }
            }
            _ => out.push(RunEvent::Note(line.to_owned())),
        }
    }
}

fn parameter_summary(parameters: Option<&Value>) -> Option<String> {
    let parameters = parameters?;
    ["file_path", "path", "pattern", "query", "command", "url"]
        .iter()
        .find_map(|key| parameters.get(*key).and_then(Value::as_str))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcode::transcode_all;

    const STREAM: &str = include_str!("../../tests/fixtures/streams/gemini_tool.jsonl");

    #[test]
    fn the_answer_is_assembled_from_its_streamed_chunks() {
        let text = transcode_all(ProviderId::Gemini, STREAM)
            .into_iter()
            .filter_map(|event| match event {
                RunEvent::Text { chunk, .. } => Some(chunk),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(text, "- pick_provider\n- classify");
    }

    #[test]
    fn the_search_it_ran_is_a_tool_call() {
        let events = transcode_all(ProviderId::Gemini, STREAM);
        let started = events
            .iter()
            .find_map(|event| match event {
                RunEvent::ToolStarted { name, summary, .. } => {
                    Some((name.clone(), summary.clone()))
                }
                _ => None,
            })
            .expect("gemini grepped the file");
        assert_eq!(started.0, "search_file_content");
        assert!(started.1.contains("def"), "the pattern summarises the call");
        assert!(events.iter().any(|event| matches!(
            event,
            RunEvent::ToolFinished { outcome, .. } if *outcome == ToolOutcome::Ok
        )));
    }

    #[test]
    fn the_model_and_session_come_from_init() {
        let started = transcode_all(ProviderId::Gemini, STREAM)
            .into_iter()
            .find_map(|event| match event {
                RunEvent::Started { session_id, model } => Some((session_id, model)),
                _ => None,
            })
            .expect("init opens the run");
        assert_eq!(
            started.0.as_deref(),
            Some("7d279839-13d8-4bf0-b081-564a0d50c274")
        );
        assert_eq!(started.1.unwrap().id, "gemini-2.5-pro");
    }
}
