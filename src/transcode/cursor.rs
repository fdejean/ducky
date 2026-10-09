//! Cursor CLI `--print --output-format stream-json --stream-partial-output`.
//!
//! Grounded in Cursor's output-format reference and installed 2026.10.01 CLI.
//! Timestamped deltas carry new text; buffered model-call/final flushes repeat it.
//! ACP has its own standard transcoder and is never parsed as this wire format.
use super::Transcoder;
use crate::{
    agent::event::{AgentPath, RunEvent, ToolOutcome},
    provider::metadata::ModelIdentity,
};
use serde_json::Value;

#[derive(Default)]
pub struct Cursor {
    streamed: bool,
    prose: String,
}
impl Cursor {
    fn prose(&mut self, text: &str, out: &mut Vec<RunEvent>) {
        if text.is_empty() {
            return;
        }
        self.prose.push_str(text);
        out.push(RunEvent::Text {
            path: AgentPath::root(),
            chunk: text.to_owned(),
        });
    }
}
impl Transcoder for Cursor {
    fn line(&mut self, line: &str, out: &mut Vec<RunEvent>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("system") if value.get("subtype").and_then(Value::as_str) == Some("init") => {
                out.push(RunEvent::Started {
                    session_id: value
                        .get("session_id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned),
                    model: value
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(|id| ModelIdentity {
                            id: id.to_owned(),
                            display_name: id.to_owned(),
                        }),
                });
            }
            Some("assistant") => {
                let delta =
                    value.get("timestamp_ms").is_some() && value.get("model_call_id").is_none();
                if delta {
                    self.streamed = true;
                }
                if value.get("model_call_id").is_some() || (!delta && self.streamed) {
                    return;
                }
                if let Some(content) = value.pointer("/message/content").and_then(Value::as_array) {
                    for block in content {
                        if block.get("type").and_then(Value::as_str) == Some("text")
                            && let Some(text) = block.get("text").and_then(Value::as_str)
                        {
                            self.prose(text, out);
                        }
                    }
                }
            }
            Some("thinking") if value.get("subtype").and_then(Value::as_str) == Some("delta") => {
                if let Some(chunk) = value.get("text").and_then(Value::as_str) {
                    out.push(RunEvent::Reasoning {
                        path: AgentPath::root(),
                        chunk: chunk.to_owned(),
                    });
                }
            }
            Some("tool_call") => {
                let Some(call) = value.get("call_id").and_then(Value::as_str) else {
                    return;
                };
                let Some(tools) = value.get("tool_call").and_then(Value::as_object) else {
                    return;
                };
                let Some((kind, tool)) = tools
                    .iter()
                    .find(|(key, _)| key.ends_with("ToolCall") || key.as_str() == "function")
                else {
                    return;
                };
                let name = tool
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(kind.trim_end_matches("ToolCall"));
                let args = tool.get("args").unwrap_or(&Value::Null);
                let summary = args
                    .get("path")
                    .or_else(|| args.get("command"))
                    .and_then(Value::as_str)
                    .unwrap_or(name);
                match value.get("subtype").and_then(Value::as_str) {
                    Some("started") => out.push(RunEvent::ToolStarted {
                        path: AgentPath::root(),
                        call: call.to_owned(),
                        name: name.to_owned(),
                        summary: summary.to_owned(),
                    }),
                    Some("completed") => {
                        let failed =
                            tool.get("result")
                                .and_then(Value::as_object)
                                .is_some_and(|result| {
                                    result.keys().any(|key| {
                                        matches!(
                                            key.as_str(),
                                            "error" | "failure" | "rejected" | "permissionDenied"
                                        )
                                    })
                                });
                        out.push(RunEvent::ToolFinished {
                            path: AgentPath::root(),
                            call: call.to_owned(),
                            outcome: if failed {
                                ToolOutcome::Failed
                            } else {
                                ToolOutcome::Ok
                            },
                        });
                    }
                    _ => {}
                }
            }
            Some("result") => {
                if let Some(result) = value.get("result").and_then(Value::as_str) {
                    let missing = result.strip_prefix(&self.prose).map(str::to_owned);
                    if let Some(missing) = missing {
                        self.prose(&missing, out);
                    }
                }
            }
            _ => {}
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_deltas_are_not_repeated_by_buffered_or_final_flushes() {
        let mut parser = Cursor::default();
        let mut out = Vec::new();
        for value in [
            serde_json::json!({"type":"assistant","timestamp_ms":1,"message":{"content":[{"type":"text","text":"Hello "}]}}),
            serde_json::json!({"type":"assistant","timestamp_ms":2,"message":{"content":[{"type":"text","text":"world"}]}}),
            serde_json::json!({"type":"assistant","timestamp_ms":3,"model_call_id":"m1","message":{"content":[{"type":"text","text":"Hello world"}]}}),
            serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"Hello world"}]}}),
            serde_json::json!({"type":"result","result":"Hello world"}),
        ] {
            parser.line(&value.to_string(), &mut out);
        }
        assert_eq!(
            out.iter()
                .filter_map(|event| if let RunEvent::Text { chunk, .. } = event {
                    Some(chunk.as_str())
                } else {
                    None
                })
                .collect::<String>(),
            "Hello world"
        );
    }
}
