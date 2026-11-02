//! Rendering a provider's raw event log for a human — what `/details` shows.
//!
//! This is deliberately last-resort: it guesses at text in JSON it does not
//! understand. Anything Ducky renders *normally* goes through
//! [`crate::transcode`] instead, which knows what it is reading.

use crate::provider::{AgentEvent, AgentOutput, ProviderId};
use std::collections::HashSet;

impl AgentOutput {
    pub fn display_text(&self, details: bool) -> String {
        if matches!(
            self.provider,
            ProviderId::Mistral | ProviderId::OpenCode | ProviderId::Cursor
        ) && !details
        {
            let mut run = crate::agent::tree::AgentRun::new(
                crate::agent::tree::RunRole::Primary,
                self.provider,
                None,
            );
            for event in crate::transcode::normalized_output(self.provider, &self.events) {
                run.apply(event);
            }
            return run.root.text();
        }
        let mut lines = Vec::new();
        let mut seen = HashSet::new();
        for event in &self.events {
            let candidate = match event {
                AgentEvent::Text(text) => Some(text.clone()),
                AgentEvent::Stderr(text) if details => Some(format!("[stderr] {text}")),
                AgentEvent::Stderr(_) => None,
                AgentEvent::Json(value) => {
                    json_text(value).or_else(|| details.then(|| value.to_string()))
                }
            };
            if let Some(text) = candidate {
                let text = text.trim();
                if !text.is_empty() && seen.insert(text.to_owned()) {
                    lines.push(text.to_owned());
                }
            }
        }
        collapse_duplicates(lines).join("\n")
    }

    /// Everything a failed run said, stderr included.
    ///
    /// A provider explains a refusal — a rejected flag, an untrusted directory,
    /// an expired login — on stderr and exits without ever producing an answer.
    /// `display_text` hides stderr, so building a failure message from it yields
    /// an empty string exactly when the user most needs the reason.
    pub fn failure_text(&self) -> String {
        let mut lines = Vec::new();
        let mut seen = HashSet::new();
        for event in &self.events {
            let candidate = match event {
                AgentEvent::Text(text) | AgentEvent::Stderr(text) => Some(text.clone()),
                AgentEvent::Json(value) => json_text(value),
            };
            if let Some(text) = candidate {
                let text = text.trim();
                if !text.is_empty() && seen.insert(text.to_owned()) {
                    lines.push(text.to_owned());
                }
            }
        }
        if lines.is_empty() {
            return "the provider exited without output".into();
        }
        collapse_duplicates(lines).join("\n")
    }
}

fn json_text(value: &serde_json::Value) -> Option<String> {
    let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if matches!(
        kind,
        "system" | "rate_limit_event" | "thread.started" | "turn.started" | "turn.completed"
    ) {
        return None;
    }
    [
        "/part/text",
        "/error/data/message",
        "/error/message",
        "/delta/text",
        "/delta",
        "/item/text",
        "/item/content",
        "/result",
        "/text",
        "/content",
    ]
    .iter()
    .find_map(|path| value.pointer(path).and_then(value_as_text))
    .or_else(|| value.pointer("/message/content").and_then(content_text))
    .or_else(|| value.get("message").and_then(value_as_text))
}

fn value_as_text(value: &serde_json::Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| content_text(value))
}

fn content_text(value: &serde_json::Value) -> Option<String> {
    let array = value.as_array()?;
    let parts = array
        .iter()
        .filter_map(|item| item.get("text").and_then(|v| v.as_str()))
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join(""))
}

fn collapse_duplicates(lines: Vec<String>) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    for line in lines {
        if result
            .last()
            .is_some_and(|previous| line.contains(previous) && line.len() > previous.len())
        {
            result.pop();
        }
        if !result.iter().any(|previous| previous == &line) {
            result.push(line);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderId;

    #[test]
    fn cursor_acp_answers_replay_the_protocol_without_losing_deltas() {
        let output = AgentOutput {
            provider: ProviderId::Cursor,
            events: include_str!("../../tests/fixtures/streams/cursor_acp.jsonl")
                .lines()
                .map(|line| AgentEvent::Json(serde_json::from_str(line).unwrap()))
                .collect(),
            success: true,
            exit_code: Some(0),
        };
        assert_eq!(output.display_text(false), "DUCKY7319");
    }

    #[test]
    fn cursor_child_prose_never_leaks_into_completed_primary_answer() {
        let output = AgentOutput {
            provider: ProviderId::Cursor,
            events: include_str!("../../tests/fixtures/streams/cursor_child_acp.jsonl")
                .lines()
                .map(|line| AgentEvent::Json(serde_json::from_str(line).unwrap()))
                .collect(),
            success: true,
            exit_code: Some(0),
        };
        assert_eq!(
            output
                .display_text(false)
                .matches("DUCKY_CHILD_5319")
                .count(),
            1
        );
    }

    #[test]
    fn opencode_acp_answers_keep_deltas_and_exclude_child_prose() {
        let events = include_str!("../../tests/fixtures/streams/opencode_child_acp.jsonl")
            .lines()
            .map(|line| AgentEvent::Json(serde_json::from_str(line).unwrap()))
            .collect();
        let output = AgentOutput {
            provider: ProviderId::OpenCode,
            events,
            success: true,
            exit_code: Some(0),
        };
        assert_eq!(output.display_text(false).trim(), "DUCKY_CHILD_5319");
    }

    #[test]
    fn opencode_cli_answers_use_the_cli_transcoder() {
        let events = vec![
            AgentEvent::Json(
                serde_json::json!({"type":"text", "sessionID":"native", "part":{"id":"one", "text":"Hello "}}),
            ),
            AgentEvent::Json(
                serde_json::json!({"type":"text", "sessionID":"native", "part":{"id":"two", "text":"there"}}),
            ),
        ];
        let output = AgentOutput {
            provider: ProviderId::OpenCode,
            events,
            success: true,
            exit_code: Some(0),
        };
        assert_eq!(output.display_text(false), "Hello there");
    }

    #[test]
    fn hides_claude_protocol_and_keeps_answer() {
        let output = AgentOutput {
            provider: ProviderId::Claude,
            success: true,
            exit_code: Some(0),
            events: vec![
                AgentEvent::Json(
                    serde_json::json!({"type":"system","subtype":"init","tools":["Bash"]}),
                ),
                AgentEvent::Json(serde_json::json!({"type":"result","result":"Hello there"})),
                AgentEvent::Json(serde_json::json!({"type":"rate_limit_event","status":"allowed"})),
            ],
        };
        assert_eq!(output.display_text(false), "Hello there");
        assert!(output.display_text(true).contains("Hello there"));
    }

    /// A provider that refuses to start says why on stderr and produces no
    /// answer, which is how `codex exited with Some(1):` reached a user with
    /// nothing after the colon.
    #[test]
    fn a_refusal_explains_itself_instead_of_failing_silently() {
        let output = AgentOutput {
            provider: ProviderId::Codex,
            success: false,
            exit_code: Some(1),
            events: vec![AgentEvent::Stderr(
                "Not inside a trusted directory and --skip-git-repo-check was not specified."
                    .into(),
            )],
        };
        assert_eq!(output.display_text(false), "");
        assert!(output.failure_text().contains("trusted directory"));
    }

    #[test]
    fn a_silent_failure_still_says_something() {
        let output = AgentOutput {
            provider: ProviderId::Codex,
            success: false,
            exit_code: Some(1),
            events: Vec::new(),
        };
        assert_eq!(output.failure_text(), "the provider exited without output");
    }
}
