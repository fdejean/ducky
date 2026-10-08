//! The Agent Client Protocol's `session/update` stream.
//!
//! ACP <https://agentclientprotocol.com> is a standard rather than one vendor's
//! format, so this transcoder is named for the protocol and not for a provider.
//! Vibe speaks it through its `vibe-acp` binary.
//!
//! Only the notification stream is translated here. The requests ACP sends *to*
//! Ducky — permission prompts — are a conversation rather than narration, and
//! belong to [`crate::provider::interactive::acp`].
//!
//! # No file edits
//!
//! This transcoder emits no [`RunEvent::FileEdited`], so an ACP agent's changes
//! do not reach the diff viewer. The protocol does define a place for them — a
//! `tool_call` may carry `content` blocks of a `diff` kind, alongside the
//! `locations` it touched — but whether Vibe populates either is unverified:
//! `tests/fixtures/streams/vibe_tool.jsonl` is a real captured run and contains
//! neither, and the tests here never invoke a model.
//!
//! Writing the parser from the specification and shipping it untested would be
//! the mistake [`super::codex_app_server`] documents — a payload that is nearly
//! right fails silently. Capture a Vibe run that edits a file, and this becomes
//! a small change against a real example rather than against a document.

use crate::{
    agent::event::{AgentPath, RunEvent, ToolOutcome},
    provider::metadata::ModelIdentity,
    transcode::Transcoder,
    usage::UsageSample,
};
use serde_json::Value;

#[derive(Default)]
pub struct Acp;

impl Transcoder for Acp {
    fn line(&mut self, line: &str, out: &mut Vec<RunEvent>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        // A reply rather than a notification. Two of them say things no
        // `session/update` ever does: the session's own reply names the session
        // and the model serving it, and the reply that ends the turn is the only
        // report of what the turn spent.
        if let Some(result) = value.get("result") {
            if let Some(session_id) = result.get("sessionId").and_then(Value::as_str) {
                out.push(RunEvent::Started {
                    session_id: Some(session_id.to_owned()),
                    model: model(result),
                });
            }
            if let Some(sample) = usage(result.get("usage")) {
                out.push(RunEvent::Usage {
                    path: AgentPath::root(),
                    sample,
                });
            }
            return;
        }
        if value.get("method").and_then(Value::as_str) != Some("session/update") {
            return;
        }
        let Some(update) = value.pointer("/params/update") else {
            return;
        };
        let root = AgentPath::root();
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("agent_message_chunk") => {
                if let Some(chunk) = text(update.get("content")) {
                    out.push(RunEvent::Text { path: root, chunk });
                }
            }
            Some("agent_thought_chunk") => {
                if let Some(chunk) = text(update.get("content")) {
                    out.push(RunEvent::Reasoning { path: root, chunk });
                }
            }
            Some("tool_call") => {
                let Some(call) = call_id(update) else {
                    return;
                };
                out.push(RunEvent::ToolStarted {
                    path: root,
                    call,
                    name: update
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_owned(),
                    summary: update
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                });
            }
            // A call is only finished once ACP says so. `pending` and
            // `in_progress` are the same call still running, and reporting them
            // as finished would collapse the tool's whole life into one instant.
            Some("tool_call_update") => {
                let Some(call) = call_id(update) else {
                    return;
                };
                let outcome = match update.get("status").and_then(Value::as_str) {
                    Some("completed") => ToolOutcome::Ok,
                    Some("failed") => ToolOutcome::Failed,
                    _ => return,
                };
                out.push(RunEvent::ToolFinished {
                    path: root,
                    call,
                    outcome,
                });
            }
            _ => {}
        }
    }
}

/// The model the session is serving, from the config the agent publishes with it.
///
/// ACP has no field for "the model", so this reads the `model` entry of the
/// `configOptions` an agent offers — which is where Vibe puts it, and which is
/// the same list the user would pick from in its own UI. An agent that publishes
/// no such option says nothing about its model, and nothing is what is reported.
fn model(result: &Value) -> Option<ModelIdentity> {
    let id = result
        .get("configOptions")
        .and_then(Value::as_array)?
        .iter()
        .find(|option| option.get("id").and_then(Value::as_str) == Some("model"))?
        .get("currentValue")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?;
    Some(ModelIdentity {
        id: id.to_owned(),
        display_name: id.to_owned(),
    })
}

/// What the finished turn reports it spent.
///
/// Vibe's counters cover the current agent process. Its ACP `load_session`
/// restores messages into a fresh agent loop without restoring token counters.
/// Ducky starts a fresh process for each turn, so the reply counts that turn,
/// including its tool iterations, rather than earlier turns in the restored chat.
fn usage(usage: Option<&Value>) -> Option<UsageSample> {
    let usage = usage?;
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let (input, output) = (count("inputTokens"), count("outputTokens"));
    (input > 0 || output > 0).then(|| UsageSample {
        input_tokens: input,
        output_tokens: output,
        ..UsageSample::default()
    })
}

fn call_id(update: &Value) -> Option<String> {
    update
        .get("toolCallId")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// ACP content is a block, and may also be a bare string on some agents.
fn text(content: Option<&Value>) -> Option<String> {
    let content = content?;
    content
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| content.as_str())
        .map(str::to_owned)
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn events(lines: &[Value]) -> Vec<RunEvent> {
        let mut out = Vec::new();
        let mut transcoder = Acp;
        for line in lines {
            transcoder.line(&line.to_string(), &mut out);
        }
        out
    }

    fn update(update: Value) -> Value {
        json!({"jsonrpc": "2.0", "method": "session/update",
               "params": {"sessionId": "s1", "update": update}})
    }

    #[test]
    fn prose_arrives_in_chunks() {
        let out = events(&[
            update(json!({"sessionUpdate": "agent_message_chunk",
                          "content": {"type": "text", "text": "Done. "}})),
            update(json!({"sessionUpdate": "agent_message_chunk",
                          "content": {"type": "text", "text": "Removed it."}})),
        ]);
        assert_eq!(
            out,
            vec![
                RunEvent::Text {
                    path: AgentPath::root(),
                    chunk: "Done. ".into()
                },
                RunEvent::Text {
                    path: AgentPath::root(),
                    chunk: "Removed it.".into()
                },
            ]
        );
    }

    #[test]
    fn session_reply_reports_the_native_id_and_actual_model() {
        let out = events(&[json!({"jsonrpc": "2.0", "id": 2, "result": {
            "sessionId": "native-chat",
            "configOptions": [{"id": "model", "currentValue": "devstral"}]
        }})]);
        assert!(
            matches!(out.as_slice(), [RunEvent::Started { session_id: Some(id), model: Some(model) }]
            if id == "native-chat" && model.id == "devstral")
        );
    }

    #[test]
    fn final_reply_reports_usage_without_inventing_missing_fields() {
        let out = events(&[json!({"jsonrpc": "2.0", "id": 4, "result": {
            "stopReason": "end_turn", "usage": {"inputTokens": 120, "outputTokens": 17}
        }})]);
        assert!(matches!(out.as_slice(), [RunEvent::Usage { path, sample }]
            if path.is_root() && sample.input_tokens == 120 && sample.output_tokens == 17
                && sample.cache_tokens == 0 && sample.cost_usd == 0.0));
        for usage in [
            Value::Null,
            json!({}),
            json!({"inputTokens": -1, "outputTokens": "17"}),
        ] {
            assert!(events(&[json!({"result": {"usage": usage}})]).is_empty());
        }
    }

    #[test]
    fn missing_model_is_not_guessed() {
        for options in [
            Value::Null,
            json!([]),
            json!([{"id": "model", "currentValue": ""}]),
        ] {
            let out = events(&[json!({"result": {"sessionId": "s", "configOptions": options}})]);
            assert!(matches!(
                out.as_slice(),
                [RunEvent::Started { model: None, .. }]
            ));
        }
    }

    /// The id ties the two halves together, which is what lets the transcript
    /// show a tool as running and then settle it in place.
    #[test]
    fn a_tool_call_starts_and_finishes_under_one_id() {
        let out = events(&[
            update(json!({"sessionUpdate": "tool_call", "toolCallId": "t1",
                          "title": "bash: rm -f hello.txt", "kind": "execute",
                          "status": "pending"})),
            update(
                json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1",
                          "status": "completed"}),
            ),
        ]);
        assert_eq!(
            out,
            vec![
                RunEvent::ToolStarted {
                    path: AgentPath::root(),
                    call: "t1".into(),
                    name: "execute".into(),
                    summary: "bash: rm -f hello.txt".into()
                },
                RunEvent::ToolFinished {
                    path: AgentPath::root(),
                    call: "t1".into(),
                    outcome: ToolOutcome::Ok
                },
            ]
        );
    }

    /// A call that is merely still running must not be reported as finished.
    #[test]
    fn an_in_progress_update_is_not_a_finished_tool() {
        assert!(
            events(&[update(json!({"sessionUpdate": "tool_call_update",
                                   "toolCallId": "t1", "status": "in_progress"}))])
            .is_empty()
        );
    }

    #[test]
    fn a_failed_tool_says_so() {
        let out = events(&[update(json!({"sessionUpdate": "tool_call_update",
                                         "toolCallId": "t1", "status": "failed"}))]);
        assert!(matches!(
            out.as_slice(),
            [RunEvent::ToolFinished {
                outcome: ToolOutcome::Failed,
                ..
            }]
        ));
    }

    /// ACP carries plenty Ducky has no use for, and a JSON-RPC response is not a
    /// notification at all. Neither is narration.
    #[test]
    fn everything_that_is_not_narration_is_ignored() {
        assert!(
            events(&[
                json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 1}}),
                update(json!({"sessionUpdate": "available_commands_update"})),
                json!({"jsonrpc": "2.0", "method": "session/request_permission"}),
            ])
            .is_empty()
        );
    }
}
