//! `claude -p --output-format stream-json --verbose`.
//!
//! Claude is the only provider that currently nests agents. It reports the
//! nesting with `parent_tool_use_id`: every event a sub-agent produces carries
//! the id of the tool call that spawned it.
//!
//! The tool that spawns an agent is *not* identified by name. It is called
//! `Agent` today and was called `Task` before, so keying on the name would break
//! on the next rename. Instead a call becomes an agent when either the provider
//! describes it as one (`input.subagent_type`), or when events start arriving
//! that claim it as their parent. The second rule is what makes this survive a
//! rename, and it is why the transcoder has to be stateful.

use super::Transcoder;
use crate::{
    agent::event::{AgentPath, FileChange, FileEdit, RunEvent, ToolOutcome},
    provider::ProviderId,
    provider::metadata::{ModelIdentity, friendly_model_name},
    usage::UsageSample,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct Claude {
    /// The agent that issued each tool call, so a call's own events and its
    /// result can be attributed to the right place in the tree.
    caller: HashMap<String, AgentPath>,
    /// Calls that have been announced as agents, and the path of the agent each
    /// one spawned.
    agents: HashMap<String, AgentPath>,
    /// What a call looked like, kept only until it is either resolved as a tool
    /// or promoted to an agent.
    pending: HashMap<String, PendingCall>,
    /// Messages whose tokens have already been counted. One assistant message is
    /// split across an event per content block, and every one of those events
    /// repeats the same `usage`, so counting each event would multiply an
    /// agent's tokens by the number of blocks it happened to produce.
    counted: HashSet<String>,
}

struct PendingCall {
    name: String,
    summary: String,
    prompt: Option<String>,
    kind: Option<String>,
    /// The files this call said it would change, held until the result says it
    /// did. Claude announces an edit in the `tool_use` and only reports whether
    /// it applied in the `tool_result`, and an edit that was refused or failed
    /// is not a change to show.
    edits: Vec<FileEdit>,
}

impl Claude {
    /// The agent an event belongs to, promoting the parent call to an agent the
    /// first time one of its children is seen.
    fn resolve(&mut self, parent: Option<&str>, out: &mut Vec<RunEvent>) -> AgentPath {
        let Some(call) = parent else {
            return AgentPath::root();
        };
        if let Some(path) = self.agents.get(call) {
            return path.clone();
        }
        let caller = self.caller.get(call).cloned().unwrap_or_default();
        let path = caller.child(call);
        self.agents.insert(call.to_owned(), path.clone());
        // The provider never said this was an agent, but something is running
        // inside it, so it is one. Announce it before its first event so the UI
        // never has to render an event for an agent it has not heard of.
        let pending = self.pending.remove(call);
        out.push(RunEvent::AgentSpawned {
            path: path.clone(),
            kind: pending.as_ref().and_then(|call| call.kind.clone()),
            label: pending
                .as_ref()
                .map(|call| call.summary.clone())
                .filter(|summary| !summary.is_empty())
                .or_else(|| pending.as_ref().map(|call| call.name.clone()))
                .unwrap_or_else(|| "sub-agent".to_owned()),
            prompt: pending.and_then(|call| call.prompt),
            model: None,
        });
        path
    }

    fn assistant(&mut self, value: &Value, out: &mut Vec<RunEvent>) {
        let path = self.resolve(parent_of(value), out);
        let message = value.get("message");
        let model = message
            .and_then(|message| message.get("model"))
            .and_then(Value::as_str)
            .map(model_identity);

        for block in content_blocks(message) {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        out.push(RunEvent::Text {
                            path: path.clone(),
                            chunk: text.to_owned(),
                        });
                    }
                }
                Some("thinking") => {
                    if let Some(text) = block.get("thinking").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        out.push(RunEvent::Reasoning {
                            path: path.clone(),
                            chunk: text.to_owned(),
                        });
                    }
                }
                Some("tool_use") => self.tool_use(block, &path, model.clone(), out),
                _ => {}
            }
        }

        let fresh = message
            .and_then(|message| message.get("id"))
            .and_then(Value::as_str)
            .is_none_or(|id| self.counted.insert(id.to_owned()));
        if fresh
            && let Some(sample) = usage_sample(message.and_then(|message| message.get("usage")))
        {
            out.push(RunEvent::Usage {
                path: path.clone(),
                sample,
            });
        }
    }

    fn tool_use(
        &mut self,
        block: &Value,
        caller: &AgentPath,
        model: Option<ModelIdentity>,
        out: &mut Vec<RunEvent>,
    ) {
        let Some(call) = block.get("id").and_then(Value::as_str) else {
            return;
        };
        let name = block
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_owned();
        let input = block.get("input");
        let kind = input
            .and_then(|input| input.get("subagent_type"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let prompt = input
            .and_then(|input| input.get("prompt"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let summary = tool_summary(&name, input);

        self.caller.insert(call.to_owned(), caller.clone());

        // The provider named this an agent up front, so the header can appear
        // immediately rather than when its first event arrives.
        if kind.is_some() {
            let path = caller.child(call);
            self.agents.insert(call.to_owned(), path.clone());
            out.push(RunEvent::AgentSpawned {
                path,
                kind,
                label: summary,
                prompt,
                model,
            });
            return;
        }

        self.pending.insert(
            call.to_owned(),
            PendingCall {
                name: name.clone(),
                summary: summary.clone(),
                prompt,
                kind,
                edits: tool_edits(&name, input),
            },
        );
        out.push(RunEvent::ToolStarted {
            path: caller.clone(),
            call: call.to_owned(),
            name,
            summary,
        });
    }

    /// A `user` event is either a tool result being handed back, or the prompt
    /// that opened a sub-agent. Neither is the assistant speaking, so no text is
    /// emitted: the prompt already appears in the sub-agent's header, and
    /// echoing it into the transcript is exactly the bug this replaces.
    fn user(&mut self, value: &Value, out: &mut Vec<RunEvent>) {
        let path = self.resolve(parent_of(value), out);
        for block in content_blocks(value.get("message")) {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(call) = block.get("tool_use_id").and_then(Value::as_str) else {
                continue;
            };
            let outcome = if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                ToolOutcome::Failed
            } else {
                ToolOutcome::Ok
            };
            // A result addressed to a call that spawned an agent closes the
            // agent, not a tool: it carries the agent's report back to its
            // caller.
            if let Some(agent) = self.agents.get(call).cloned() {
                out.push(RunEvent::AgentFinished { path: agent });
                continue;
            }
            // The edits this call announced land now, and only if it worked: a
            // refused or failed edit is not a change to show anyone.
            if let Some(pending) = self.pending.remove(call)
                && outcome == ToolOutcome::Ok
            {
                out.extend(pending.edits.into_iter().map(|edit| RunEvent::FileEdited {
                    path: path.clone(),
                    edit,
                }));
            }
            out.push(RunEvent::ToolFinished {
                path: path.clone(),
                call: call.to_owned(),
                outcome,
            });
        }
    }
}

impl Transcoder for Claude {
    fn line(&mut self, line: &str, out: &mut Vec<RunEvent>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            if !line.trim().is_empty() {
                out.push(RunEvent::Note(line.to_owned()));
            }
            return;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("system") if value.get("subtype").and_then(Value::as_str) == Some("init") => {
                out.push(RunEvent::Started {
                    session_id: string(&value, "session_id"),
                    model: value
                        .get("model")
                        .and_then(Value::as_str)
                        .map(model_identity),
                });
            }
            Some("assistant") => self.assistant(&value, out),
            Some("user") => self.user(&value, out),
            // `result` restates the whole run's tokens. Per-agent counts are
            // built from the per-message figures above, so adding this total to
            // them would count every token twice. Session-wide totals and cost
            // are still read from the raw output by [`crate::usage`].
            Some("result") => out.push(RunEvent::Note(line.to_owned())),
            // Hook chatter, task progress pings and rate-limit notices are
            // protocol, not conversation. They stay available under /details.
            _ => out.push(RunEvent::Note(line.to_owned())),
        }
    }
}

fn parent_of(value: &Value) -> Option<&str> {
    value
        .get("parent_tool_use_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

fn content_blocks(message: Option<&Value>) -> impl Iterator<Item = &Value> {
    message
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
        .map(|blocks| blocks.iter())
        .unwrap_or_default()
}

fn string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn model_identity(id: &str) -> ModelIdentity {
    ModelIdentity {
        display_name: friendly_model_name(ProviderId::Claude, id),
        id: id.to_owned(),
    }
}

/// A one-line description of what a tool call is doing, for the transcript.
/// Every tool spells its subject differently, so the common ones are named and
/// the rest fall back to the tool's own name.
/// The files a Claude tool call says it will change.
///
/// Claude does not hand over a diff. `Edit` reports the fragment it matched and
/// the fragment that replaced it, and nothing about where in the file either one
/// sits — so that is what Ducky keeps. Reconstructing line numbers would mean
/// re-reading the file and guessing which occurrence was meant, and a viewer
/// showing a guessed line number is worse than one showing none.
///
/// Only the tools whose shape is known are read. A tool Ducky has not heard of
/// still appears in the transcript as a tool call; it simply contributes no
/// change, which is the honest answer rather than a parsed one.
fn tool_edits(name: &str, input: Option<&Value>) -> Vec<FileEdit> {
    let Some(input) = input else {
        return Vec::new();
    };
    let field = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let Some(file) = input.get("file_path").and_then(Value::as_str) else {
        return Vec::new();
    };
    let file = file.to_owned();
    match name {
        "Edit" => vec![FileEdit {
            file,
            change: FileChange::Replacement {
                before: field("old_string"),
                after: field("new_string"),
            },
        }],
        "Write" => vec![FileEdit {
            file,
            change: FileChange::Written(field("content")),
        }],
        // One call, several replacements, all to the same file.
        "MultiEdit" => input
            .get("edits")
            .and_then(Value::as_array)
            .map(|edits| {
                edits
                    .iter()
                    .map(|edit| {
                        let part = |key: &str| {
                            edit.get(key)
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned()
                        };
                        FileEdit {
                            file: file.clone(),
                            change: FileChange::Replacement {
                                before: part("old_string"),
                                after: part("new_string"),
                            },
                        }
                    })
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn tool_summary(name: &str, input: Option<&Value>) -> String {
    let Some(input) = input else {
        return name.to_owned();
    };
    for key in [
        "description",
        "file_path",
        "path",
        "command",
        "pattern",
        "query",
        "url",
    ] {
        if let Some(value) = input.get(key).and_then(Value::as_str)
            && !value.is_empty()
        {
            return value.to_owned();
        }
    }
    name.to_owned()
}

fn usage_sample(usage: Option<&Value>) -> Option<UsageSample> {
    let usage = usage?;
    let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or_default();
    let sample = UsageSample {
        input_tokens: field("input_tokens"),
        output_tokens: field("output_tokens"),
        cache_tokens: field("cache_read_input_tokens") + field("cache_creation_input_tokens"),
        ..UsageSample::default()
    };
    let empty = sample.input_tokens == 0 && sample.output_tokens == 0 && sample.cache_tokens == 0;
    (!empty).then_some(sample)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcode::transcode_all;

    const STREAM: &str = include_str!("../../tests/fixtures/streams/claude_subagent.jsonl");

    fn events() -> Vec<RunEvent> {
        transcode_all(ProviderId::Claude, STREAM)
    }

    /// Drives one tool call through to its result, the way the wire does.
    fn edited(name: &str, input: serde_json::Value, ok: bool) -> Vec<FileEdit> {
        let mut claude = Claude::default();
        let mut out = Vec::new();
        let use_line = serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "tool_use", "id": "t1", "name": name, "input": input}]}
        });
        claude.line(&use_line.to_string(), &mut out);
        let result_line = serde_json::json!({
            "type": "user",
            "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t1", "is_error": !ok}
            ]}
        });
        claude.line(&result_line.to_string(), &mut out);
        out.into_iter()
            .filter_map(|event| match event {
                RunEvent::FileEdited { edit, .. } => Some(edit),
                _ => None,
            })
            .collect()
    }

    /// Claude reports the fragment it replaced and what replaced it — no line
    /// numbers, no context. Ducky keeps exactly that rather than reconstructing
    /// a position the provider never gave.
    #[test]
    fn an_edit_is_the_fragment_claude_reported_and_no_more() {
        let edits = edited(
            "Edit",
            serde_json::json!({
                "file_path": "/work/src/main.rs",
                "old_string": "fn old() {}",
                "new_string": "fn new() {}"
            }),
            true,
        );
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].file, "/work/src/main.rs");
        assert_eq!(
            edits[0].change,
            FileChange::Replacement {
                before: "fn old() {}".into(),
                after: "fn new() {}".into()
            }
        );
    }

    /// The edit is announced in the `tool_use` and only *applies* if the result
    /// says so. A refused or failed edit is not a change to show anyone.
    #[test]
    fn a_failed_edit_never_becomes_a_change() {
        let input = serde_json::json!({
            "file_path": "/work/src/main.rs",
            "old_string": "a", "new_string": "b"
        });
        assert!(edited("Edit", input, false).is_empty());
    }

    #[test]
    fn a_written_file_is_its_whole_contents() {
        let edits = edited(
            "Write",
            serde_json::json!({"file_path": "/work/new.rs", "content": "one\ntwo"}),
            true,
        );
        assert_eq!(edits[0].change, FileChange::Written("one\ntwo".into()));
    }

    #[test]
    fn a_multi_edit_is_one_change_per_replacement_in_one_file() {
        let edits = edited(
            "MultiEdit",
            serde_json::json!({
                "file_path": "/work/src/lib.rs",
                "edits": [
                    {"old_string": "a", "new_string": "b"},
                    {"old_string": "c", "new_string": "d"}
                ]
            }),
            true,
        );
        assert_eq!(edits.len(), 2);
        assert!(edits.iter().all(|edit| edit.file == "/work/src/lib.rs"));
    }

    /// A tool Ducky has not heard of still shows as a tool call. Contributing no
    /// change is the honest answer; guessing at its shape is not.
    #[test]
    fn a_tool_that_is_not_an_edit_contributes_no_change() {
        let input = serde_json::json!({"file_path": "/work/src/main.rs"});
        assert!(edited("Read", input.clone(), true).is_empty());
        assert!(edited("SomeFutureTool", input, true).is_empty());
    }

    #[test]
    fn the_recorded_run_produces_exactly_one_subagent() {
        let spawned = events()
            .into_iter()
            .filter_map(|event| match event {
                RunEvent::AgentSpawned {
                    path, kind, label, ..
                } => Some((path, kind, label)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(spawned.len(), 1, "the fixture launches one Explore agent");
        let (path, kind, label) = &spawned[0];
        assert_eq!(path.depth(), 1, "it hangs off the root agent");
        assert_eq!(kind.as_deref(), Some("Explore"));
        assert_eq!(label, "Find functions in src/");
    }

    /// The sub-agent's own work belongs to the sub-agent. Before this existed,
    /// its tool calls and prose were merged into the primary's answer.
    #[test]
    fn the_subagents_work_is_attributed_to_it_and_not_to_the_primary() {
        let events = events();
        let agent = events
            .iter()
            .find_map(|event| match event {
                RunEvent::AgentSpawned { path, .. } => Some(path.clone()),
                _ => None,
            })
            .expect("an agent was spawned");

        let nested_tools = events
            .iter()
            .filter(|event| matches!(event, RunEvent::ToolStarted { path, .. } if *path == agent))
            .count();
        assert_eq!(
            nested_tools, 3,
            "the Explore agent ran a Bash and two Reads"
        );

        let root_tools = events
            .iter()
            .filter(|event| matches!(event, RunEvent::ToolStarted { path, .. } if path.is_root()))
            .count();
        assert_eq!(
            root_tools, 0,
            "the primary's only call was the agent itself, which is not a tool"
        );

        assert!(
            events
                .iter()
                .any(|event| matches!(event, RunEvent::AgentFinished { path } if *path == agent)),
            "the agent's tool_result closes the agent"
        );
    }

    #[test]
    fn the_primary_keeps_its_own_prose() {
        let root_text = events()
            .into_iter()
            .filter_map(|event| match event {
                RunEvent::Text { path, chunk } if path.is_root() => Some(chunk),
                _ => None,
            })
            .collect::<String>();
        assert!(root_text.contains("I'll launch an Explore agent"));
        assert!(root_text.contains("The Explore agent found three functions"));
        assert!(
            !root_text.contains("Search the src/ directory"),
            "the sub-agent's prompt is not the primary's speech"
        );
    }

    #[test]
    fn the_session_and_model_come_from_init() {
        let started = events()
            .into_iter()
            .find_map(|event| match event {
                RunEvent::Started { session_id, model } => Some((session_id, model)),
                _ => None,
            })
            .expect("init opens the run");
        assert_eq!(
            started.0.as_deref(),
            Some("cebe0fed-5db0-42ec-aa6b-7e1e405ca630")
        );
        assert_eq!(started.1.unwrap().display_name, "Claude Opus 4.8");
    }

    /// The spawning tool is called `Agent` today and `Task` yesterday. Nesting is
    /// detected from the stream's shape, so a rename cannot hide a sub-agent.
    #[test]
    fn an_unknown_spawning_tool_is_still_recognised_as_an_agent() {
        let stream = [
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"call_1","name":"SomethingNewEntirely","input":{"description":"do the thing"}}]}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"call_1","message":{"role":"assistant","content":[{"type":"text","text":"working inside"}]}}"#,
        ]
        .join("\n");

        let events = transcode_all(ProviderId::Claude, &stream);
        let agent = events
            .iter()
            .find_map(|event| match event {
                RunEvent::AgentSpawned { path, label, .. } => Some((path.clone(), label.clone())),
                _ => None,
            })
            .expect("a call that gets children is an agent, whatever it is called");
        assert_eq!(agent.1, "do the thing");
        assert!(
            events.iter().any(|event| {
                matches!(event, RunEvent::Text { path, chunk } if *path == agent.0 && chunk == "working inside")
            }),
            "its text is attributed to it, not to the root"
        );
    }

    /// Claude splits one message into an event per content block and repeats the
    /// message's `usage` on each. The recorded run has four distinct messages —
    /// two from the primary, two from the Explore agent — across six events.
    #[test]
    fn tokens_are_counted_once_per_message_not_once_per_content_block() {
        let usage = events()
            .into_iter()
            .filter_map(|event| match event {
                RunEvent::Usage { path, sample } => Some((path, sample)),
                _ => None,
            })
            .collect::<Vec<_>>();

        let root = usage.iter().filter(|(path, _)| path.is_root()).count();
        let nested = usage.iter().filter(|(path, _)| !path.is_root()).count();
        assert_eq!(root, 2, "the primary sent two messages, not three events");
        assert_eq!(nested, 2, "the Explore agent sent two messages");

        let nested_output: u64 = usage
            .iter()
            .filter(|(path, _)| !path.is_root())
            .map(|(_, sample)| sample.output_tokens)
            .sum();
        assert_eq!(
            nested_output, 4,
            "1 + 3, not 1 + 3 + 3 — the repeated block would inflate it"
        );
    }

    #[test]
    fn a_failed_tool_is_reported_as_failed() {
        let stream = [
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"call_1","name":"Bash","input":{"command":"false"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"call_1","is_error":true}]}}"#,
        ]
        .join("\n");
        assert!(transcode_all(ProviderId::Claude, &stream).iter().any(
            |event| matches!(event, RunEvent::ToolFinished { outcome, .. } if *outcome == ToolOutcome::Failed)
        ));
    }
}
