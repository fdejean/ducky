//! OpenCode `run --format json` events. ACP uses the separate shared transcoder.
//!
//! The CLI wraps completed text/tool/step parts with a native `sessionID`.
//! Unknown parts are ignored rather than displayed as invented tools.
use super::Transcoder;
use crate::{
    agent::event::{AgentPath, RunEvent, ToolOutcome},
    usage::UsageSample,
};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Default)]
pub struct OpenCode {
    session: Option<String>,
    parts: HashSet<String>,
}

impl Transcoder for OpenCode {
    fn line(&mut self, line: &str, out: &mut Vec<RunEvent>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if let Some(id) = value
            .get("sessionID")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            && self.session.as_deref() != Some(id)
        {
            self.session = Some(id.to_owned());
            out.push(RunEvent::Started {
                session_id: self.session.clone(),
                model: None,
            });
        }
        let part = value.get("part").unwrap_or(&Value::Null);
        if let Some(id) = part.get("id").and_then(Value::as_str)
            && !self.parts.insert(id.to_owned())
        {
            return;
        }
        let path = AgentPath::root();
        match value.get("type").and_then(Value::as_str) {
            Some("text" | "reasoning") => {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if value["type"] == "text" {
                        out.push(RunEvent::Text {
                            path,
                            chunk: text.to_owned(),
                        });
                    } else {
                        out.push(RunEvent::Reasoning {
                            path,
                            chunk: text.to_owned(),
                        });
                    }
                }
            }
            Some("tool_use") => {
                let (Some(call), Some(name)) = (
                    part.get("callID")
                        .or_else(|| part.get("id"))
                        .and_then(Value::as_str),
                    part.get("tool").and_then(Value::as_str),
                ) else {
                    return;
                };
                let state = &part["state"];
                let status = state.get("status").and_then(Value::as_str);
                if !matches!(status, Some("completed" | "error")) {
                    return;
                }
                out.push(RunEvent::ToolStarted {
                    path: path.clone(),
                    call: call.to_owned(),
                    name: name.to_owned(),
                    summary: state
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or(name)
                        .to_owned(),
                });
                out.push(RunEvent::ToolFinished {
                    path,
                    call: call.to_owned(),
                    outcome: if status == Some("error") {
                        ToolOutcome::Failed
                    } else {
                        ToolOutcome::Ok
                    },
                });
            }
            Some("step_finish") => {
                let tokens = &part["tokens"];
                out.push(RunEvent::Usage {
                    path,
                    sample: UsageSample {
                        input_tokens: tokens["input"].as_u64().unwrap_or(0),
                        output_tokens: tokens["output"].as_u64().unwrap_or(0),
                        cache_tokens: tokens["cache"]["read"]
                            .as_u64()
                            .unwrap_or(0)
                            .saturating_add(tokens["cache"]["write"].as_u64().unwrap_or(0)),
                        cost_usd: part["cost"]
                            .as_f64()
                            .filter(|n| n.is_finite() && *n >= 0.0)
                            .unwrap_or(0.0),
                        ..UsageSample::default()
                    },
                });
            }
            Some("error") => {
                let error = value
                    .pointer("/error/data/message")
                    .or_else(|| value.pointer("/error/message"))
                    .and_then(Value::as_str)
                    .unwrap_or("OpenCode reported an error");
                out.push(RunEvent::Note(error.to_owned()));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_parts_preserve_identity_usage_and_ignore_unknown_types() {
        let mut parser = OpenCode::default();
        let mut events = Vec::new();
        for line in [
            r#"{"type":"step_start","sessionID":"ses_exact","part":{"id":"s1"}}"#,
            r#"{"type":"text","sessionID":"ses_exact","part":{"id":"t1","text":"Answer"}}"#,
            r#"{"type":"text","sessionID":"ses_exact","part":{"id":"t1","text":"Answer"}}"#,
            r#"{"type":"future","sessionID":"ses_exact","part":{"id":"f1"}}"#,
            r#"{"type":"tool_use","sessionID":"ses_exact","part":{"id":"tool1","callID":"call1","tool":"bash","state":{"status":"error","title":"false"}}}"#,
            r#"{"type":"step_finish","sessionID":"ses_exact","part":{"id":"s2","tokens":{"input":11,"output":7,"cache":{"read":3,"write":2}},"cost":0.01}}"#,
        ] {
            parser.line(line, &mut events);
        }
        assert!(
            matches!(&events[0], RunEvent::Started { session_id: Some(id), .. } if id == "ses_exact")
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, RunEvent::Text { .. }))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, RunEvent::ToolStarted { .. }))
                .count(),
            1
        );
        assert!(events.iter().any(|event| matches!(
            event,
            RunEvent::ToolFinished {
                outcome: ToolOutcome::Failed,
                ..
            }
        )));
        assert!(events.iter().any(|event| matches!(event, RunEvent::Usage { sample, .. } if sample.input_tokens == 11 && sample.output_tokens == 7 && sample.cache_tokens == 5)));
    }
}
