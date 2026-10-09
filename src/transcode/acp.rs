//! The Agent Client Protocol's `session/update` stream.
//!
//! ACP <https://agentclientprotocol.com> is a standard rather than one vendor's
//! format, so this transcoder is named for the protocol and not for a provider.
//! Vibe speaks it through its `vibe-acp` binary.
//!
//! Notifications and final prompt usage are translated here. The requests ACP
//! sends *to* Ducky — permission prompts — are a conversation rather than narration, and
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
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Acp {
    root_session: Option<String>,
    children: BTreeMap<String, AgentPath>,
    finished_children: BTreeSet<String>,
    usage_totals: BTreeMap<AgentPath, UsageSample>,
    resumed_usage: bool,
    prompting: bool,
}

impl Transcoder for Acp {
    fn line(&mut self, line: &str, out: &mut Vec<RunEvent>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        // Recorded outgoing requests establish the boundary between restored
        // cumulative spend and this turn. They contain no prompt text.
        match value.get("method").and_then(Value::as_str) {
            Some("session/load") => {
                self.resumed_usage = true;
                return;
            }
            Some("session/prompt") => {
                self.prompting = true;
                return;
            }
            _ => {}
        }
        // A reply rather than a notification. The session reply names the
        // session and model; the final reply can supply usage counters too.
        if let Some(result) = value.get("result") {
            if let Some(session_id) = result.get("sessionId").and_then(Value::as_str) {
                self.root_session = Some(session_id.to_owned());
                out.push(RunEvent::Started {
                    session_id: Some(session_id.to_owned()),
                    model: model(result),
                });
            }
            if let Some(sample) = usage(result.get("usage")) {
                let path = AgentPath::root();
                if let Some(previous) = self.usage_totals.get(&path) {
                    // Vibe's promptTokens includes cached tokens, whereas the
                    // domain counts cache separately. Final replies omit cache.
                    let mut sample = sample;
                    sample.cache_tokens = previous.cache_tokens;
                    sample.input_tokens = sample.input_tokens.saturating_sub(sample.cache_tokens);
                    self.cumulative_usage(path, sample, out);
                } else if !self.resumed_usage {
                    out.push(RunEvent::Usage { path, sample });
                }
            }
            return;
        }
        let method = value.get("method").and_then(Value::as_str);
        if matches!(
            method,
            Some("opencode/session/child_update" | "_opencode/session/child_update")
        ) {
            let Some(params) = value.get("params") else {
                return;
            };
            let Some(root_session) = params.get("rootSessionId").and_then(Value::as_str) else {
                return;
            };
            if self
                .root_session
                .as_deref()
                .is_some_and(|root| root != root_session)
            {
                return;
            }
            self.root_session = Some(root_session.to_owned());
            let Some(id) = params.get("childSessionId").and_then(Value::as_str) else {
                return;
            };
            let Some(parent) = params.get("parentSessionId").and_then(Value::as_str) else {
                return;
            };
            let Some(depth) = params.get("depth").and_then(Value::as_u64) else {
                return;
            };
            let Some(path) = self.child_path(
                id,
                parent,
                depth,
                params.get("title").and_then(Value::as_str),
                out,
            ) else {
                return;
            };
            match params.get("type").and_then(Value::as_str) {
                Some("update") => {
                    if let Some(update) = params.get("update") {
                        self.update(update, path, out);
                    }
                }
                Some("status")
                    if matches!(
                        params.get("status").and_then(Value::as_str),
                        Some("completed" | "failed" | "interrupted")
                    ) && self.finished_children.insert(id.to_owned()) =>
                {
                    if params.get("status").and_then(Value::as_str) == Some("completed") {
                        out.push(RunEvent::AgentFinished { path });
                    } else {
                        if let Some(error) =
                            params.pointer("/error/message").and_then(Value::as_str)
                        {
                            out.push(RunEvent::Text {
                                path: path.clone(),
                                chunk: error.to_owned(),
                            });
                        }
                        out.push(RunEvent::AgentFailed { path });
                    }
                }
                _ => {}
            }
            return;
        }
        if method != Some("session/update") {
            return;
        }
        let Some(update) = value.pointer("/params/update") else {
            return;
        };
        let session_id = value.pointer("/params/sessionId").and_then(Value::as_str);
        let parent_path = match session_id {
            Some(id) if self.root_session.as_deref() == Some(id) => AgentPath::root(),
            Some(id) if self.children.contains_key(id) => self.children[id].clone(),
            Some(id) if self.root_session.is_none() => {
                self.root_session = Some(id.to_owned());
                AgentPath::root()
            }
            Some(_) => return,
            None => AgentPath::root(),
        };
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("subagent_spawned") => {
                let (Some(id), Some(parent)) = (
                    update.get("subagentSessionId").and_then(Value::as_str),
                    session_id,
                ) else {
                    return;
                };
                let known = self.children.contains_key(id);
                let name = update.get("name").and_then(Value::as_str);
                if let Some(path) =
                    self.child_path(id, parent, parent_path.depth() as u64 + 1, name, out)
                    && !known
                    && let Some(RunEvent::AgentSpawned {
                        kind,
                        label,
                        prompt,
                        model,
                        ..
                    }) = out.last_mut()
                {
                    *kind = name.map(str::to_owned);
                    *label = name.unwrap_or("Cursor subagent").to_owned();
                    *prompt = update
                        .get("task")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    *model = update
                        .pointer("/_meta/cursor/model")
                        .and_then(Value::as_str)
                        .map(|id| ModelIdentity {
                            id: id.to_owned(),
                            display_name: id.to_owned(),
                        });
                    debug_assert_eq!(self.children.get(id), Some(&path));
                }
                return;
            }
            Some("subagent_state_update") => {
                let Some(id) = update.get("subagentSessionId").and_then(Value::as_str) else {
                    return;
                };
                let Some(path) = self
                    .children
                    .get(id)
                    .filter(|path| path.parent().as_ref() == Some(&parent_path))
                    .cloned()
                else {
                    return;
                };
                let state = update.get("state").and_then(Value::as_str);
                if matches!(
                    state,
                    Some("completed" | "failed" | "cancelled" | "disconnected")
                ) && self.finished_children.insert(id.to_owned())
                {
                    out.push(if state == Some("completed") {
                        RunEvent::AgentFinished { path }
                    } else {
                        RunEvent::AgentFailed { path }
                    });
                }
                return;
            }
            _ => {}
        }
        let path = if let Some(child) = update.pointer("/_meta/opencode~1child-session") {
            let (Some(id), Some(parent), Some(depth)) = (
                child.get("id").and_then(Value::as_str),
                child.get("parentID").and_then(Value::as_str),
                child.get("depth").and_then(Value::as_u64),
            ) else {
                return;
            };
            let Some(path) = self.child_path(
                id,
                parent,
                depth,
                child.get("title").and_then(Value::as_str),
                out,
            ) else {
                return;
            };
            path
        } else {
            parent_path
        };
        self.update(update, path, out);
    }
}

impl Acp {
    fn cumulative_usage(&mut self, path: AgentPath, sample: UsageSample, out: &mut Vec<RunEvent>) {
        let previous = self.usage_totals.entry(path.clone()).or_default();
        let delta = UsageSample {
            input_tokens: sample.input_tokens.saturating_sub(previous.input_tokens),
            output_tokens: sample.output_tokens.saturating_sub(previous.output_tokens),
            cache_tokens: sample.cache_tokens.saturating_sub(previous.cache_tokens),
            ..UsageSample::default()
        };
        // Delayed notifications and final replies may repeat older counters.
        previous.input_tokens = previous.input_tokens.max(sample.input_tokens);
        previous.output_tokens = previous.output_tokens.max(sample.output_tokens);
        previous.cache_tokens = previous.cache_tokens.max(sample.cache_tokens);
        out.push(RunEvent::Usage {
            path,
            sample: delta,
        });
    }

    // Native child-session IDs are stable across prose/tools and cannot collide
    // with a sibling. Unknown parents and contradictory depths fail closed.
    fn child_path(
        &mut self,
        id: &str,
        parent: &str,
        depth: u64,
        title: Option<&str>,
        out: &mut Vec<RunEvent>,
    ) -> Option<AgentPath> {
        if id.is_empty()
            || id == parent
            || self.root_session.as_deref() == Some(id)
            || id.len() > 1024
            || !(1..=32).contains(&depth)
        {
            return None;
        }
        let parent_path = if self.root_session.as_deref() == Some(parent) {
            AgentPath::root()
        } else {
            self.children.get(parent)?.clone()
        };
        if parent_path.depth() as u64 + 1 != depth {
            return None;
        }
        let path = parent_path.child(id);
        if let Some(existing) = self.children.get(id) {
            return (existing == &path).then_some(path);
        }
        if self.children.len() >= 1024 {
            return None;
        }
        self.children.insert(id.to_owned(), path.clone());
        out.push(RunEvent::AgentSpawned {
            path: path.clone(),
            kind: Some("subagent".to_owned()),
            label: title
                .filter(|title| !title.trim().is_empty())
                .unwrap_or("OpenCode subagent")
                .to_owned(),
            prompt: None,
            model: None,
        });
        Some(path)
    }

    fn update(&mut self, update: &Value, root: AgentPath, out: &mut Vec<RunEvent>) {
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("usage_update") => {
                // Vibe publishes billed counters separately from ACP's context
                // occupancy (`used` / `size`). Never substitute one for the other.
                if let Some(sample) = streaming_usage(update) {
                    if !self.prompting
                        || (self.resumed_usage
                            && root.is_root()
                            && !self.usage_totals.contains_key(&root))
                    {
                        self.usage_totals.insert(root, sample);
                    } else {
                        self.cumulative_usage(root, sample, out);
                    }
                }
            }
            Some("config_option_update") => {
                if root.is_root()
                    && let Some(model) = model(update)
                {
                    out.push(RunEvent::Started {
                        session_id: self.root_session.clone(),
                        model: Some(model),
                    });
                }
            }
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
                    Some("completed")
                        if update
                            .pointer("/rawOutput/error")
                            .is_some_and(|value| !value.is_null()) =>
                    {
                        ToolOutcome::Failed
                    }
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

/// ACP final replies carry input/output counters. Vibe's values are cumulative
/// session counters, including restored spend in its unified backend; recorded
/// startup updates establish the baseline before they reach `cumulative_usage`.
fn usage(value: Option<&Value>) -> Option<UsageSample> {
    let value = value?;
    let input = value.get("inputTokens").and_then(Value::as_u64);
    let output = value.get("outputTokens").and_then(Value::as_u64);
    let read = value.get("cachedReadTokens").and_then(Value::as_u64);
    let write = value.get("cachedWriteTokens").and_then(Value::as_u64);
    (input.is_some() || output.is_some() || read.is_some() || write.is_some()).then(|| {
        UsageSample {
            input_tokens: input.unwrap_or(0),
            output_tokens: output.unwrap_or(0),
            cache_tokens: read.unwrap_or(0).saturating_add(write.unwrap_or(0)),
            ..UsageSample::default()
        }
    })
}

fn streaming_usage(update: &Value) -> Option<UsageSample> {
    let meta = update.get("_meta")?;
    let input = meta.get("promptTokens").and_then(Value::as_u64)?;
    let output = meta.get("completionTokens").and_then(Value::as_u64)?;
    Some(UsageSample {
        input_tokens: input.saturating_sub(
            meta.get("cachedTokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        ),
        output_tokens: output,
        cache_tokens: meta
            .get("cachedTokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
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
        let mut transcoder = Acp::default();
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
    fn cursor_children_keep_their_own_session_and_settle_once() {
        let spawn = update(
            json!({"sessionUpdate":"subagent_spawned", "subagentSessionId":"child", "name":"generalPurpose", "task":"Read marker", "_meta":{"cursor":{"model":"composer-2.5"}}}),
        );
        let child = |update: Value| json!({"method":"session/update","params":{"sessionId":"child","update":update}});
        let finish = update(
            json!({"sessionUpdate":"subagent_state_update","subagentSessionId":"child","state":"completed"}),
        );
        let out = events(&[
            spawn.clone(),
            spawn,
            child(
                json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"CHILD-MARKER"}}),
            ),
            finish.clone(),
            finish,
            json!({"method":"session/update","params":{"sessionId":"unknown","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"must not leak"}}}}),
        ]);
        assert_eq!(
            out.iter()
                .filter(|event| matches!(event, RunEvent::AgentSpawned { .. }))
                .count(),
            1
        );
        assert_eq!(
            out.iter()
                .filter(|event| matches!(event, RunEvent::AgentFinished { .. }))
                .count(),
            1
        );
        assert!(out.iter().any(|event| matches!(event, RunEvent::Text { path, chunk } if path == &AgentPath::root().child("child") && chunk == "CHILD-MARKER")));
        assert!(!out.iter().any(
            |event| matches!(event, RunEvent::Text { chunk, .. } if chunk.contains("must not leak"))
        ));
    }

    #[test]
    fn recorded_cursor_child_keeps_its_prose_and_tools_and_finishes_once() {
        use crate::{
            ProviderId,
            agent::tree::{AgentRun, RunRole, State},
        };
        let mut transcoder = Acp::default();
        let mut events = Vec::new();
        for line in include_str!("../../tests/fixtures/streams/cursor_child_acp.jsonl").lines() {
            transcoder.line(line, &mut events);
        }
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, RunEvent::AgentSpawned { .. }))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, RunEvent::AgentFinished { .. }))
                .count(),
            1
        );
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Cursor, None);
        for event in events {
            run.apply(event);
        }
        let agents = run.agents();
        assert_eq!(agents.len(), 2);
        assert_eq!(agents[1].path, AgentPath::root().child("cursor_child"));
        assert_eq!(agents[1].text(), "`DUCKY_CHILD_5319`");
        assert_eq!(agents[1].state, State::Done);
        assert_eq!(run.root.text().matches("DUCKY_CHILD_5319").count(), 1);
    }

    #[test]
    fn recorded_cursor_acp_turn_has_one_settled_tool_and_no_invented_usage() {
        use crate::{
            ProviderId,
            agent::tree::{AgentRun, Node, RunRole},
        };
        let mut transcoder = Acp::default();
        let mut out = Vec::new();
        for line in include_str!("../../tests/fixtures/streams/cursor_acp.jsonl").lines() {
            transcoder.line(line, &mut out);
        }
        assert!(
            !out.iter()
                .any(|event| matches!(event, RunEvent::Usage { .. }))
        );
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Cursor, None);
        for event in out {
            run.apply(event);
        }
        assert_eq!(run.root.text(), "DUCKY7319");
        let tools = run
            .root
            .nodes
            .iter()
            .filter_map(|node| {
                if let Node::Tool(tool) = node {
                    Some(tool)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].outcome, Some(ToolOutcome::Ok));
    }

    #[test]
    fn recorded_opencode_child_keeps_prose_and_tools_inside_one_settled_agent() {
        use crate::{
            ProviderId,
            agent::tree::{AgentRun, Node, RunRole, State},
        };
        let mut transcoder = Acp::default();
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::OpenCode, None);
        let mut out = Vec::new();
        for line in include_str!("../../tests/fixtures/streams/opencode_child_acp.jsonl").lines() {
            transcoder.line(line, &mut out);
        }
        assert_eq!(
            out.iter()
                .filter(|event| matches!(event, RunEvent::AgentSpawned { .. }))
                .count(),
            1
        );
        for event in out {
            run.apply(event);
        }
        let agents = run.agents();
        assert_eq!(agents.len(), 2);
        let child = agents[1];
        assert_eq!(child.path, AgentPath::root().child("ses_child"));
        assert_eq!(child.label, "Read marker file");
        assert_eq!(child.text(), "DUCKY_CHILD_5319");
        assert_eq!(
            child.state,
            State::Done,
            "child settles before parent finishes"
        );
        let child_tools = child
            .nodes
            .iter()
            .filter_map(|node| {
                if let Node::Tool(tool) = node {
                    Some(tool)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(child_tools.len(), 1);
        assert_eq!(child_tools[0].call, "ses_child:call_read");
        assert_eq!(child_tools[0].outcome, Some(ToolOutcome::Ok));
        assert_eq!(
            run.root.text(),
            "DUCKY_CHILD_5319",
            "child prose must not be appended to the parent's answer"
        );
        assert_eq!(
            run.root
                .nodes
                .iter()
                .filter(|node| matches!(node, Node::Tool(_)))
                .count(),
            1
        );
        run.apply(RunEvent::Finished {
            success: true,
            exit_code: Some(0),
        });
        assert_eq!(run.state, State::Done);
        assert!(
            run.agents()
                .into_iter()
                .all(|agent| agent.state == State::Done)
        );
    }

    #[test]
    fn nested_child_paths_reject_unknown_parents_and_preserve_failure_after_parent_success() {
        use crate::{
            ProviderId,
            agent::tree::{AgentRun, RunRole, State},
        };
        let child = |id: &str, parent: &str, depth: u64, status: &str| json!({"method":"opencode/session/child_update","params":{"rootSessionId":"root","childSessionId":id,"parentSessionId":parent,"depth":depth,"type":"status","status":status}});
        let mut out = events(&[
            child("orphan", "unknown", 2, "created"),
            child("first", "root", 1, "created"),
            child("second", "first", 2, "created"),
            child("second", "root", 1, "completed"),
            child("second", "first", 2, "failed"),
            child("second", "first", 2, "failed"),
            child("first", "root", 1, "completed"),
        ]);
        assert_eq!(
            out.iter()
                .filter(|event| matches!(event, RunEvent::AgentSpawned { .. }))
                .count(),
            2
        );
        assert_eq!(
            out.iter()
                .filter(|event| matches!(event, RunEvent::AgentFailed { .. }))
                .count(),
            1
        );
        out.push(RunEvent::Finished {
            success: true,
            exit_code: Some(0),
        });
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::OpenCode, None);
        for event in out {
            run.apply(event);
        }
        let agents = run.agents();
        assert_eq!(
            agents[2].path,
            AgentPath::root().child("first").child("second")
        );
        assert_eq!(agents[2].state, State::Failed);
        assert_eq!(run.state, State::Done);
    }

    #[test]
    fn projected_standard_child_metadata_never_flattens_into_parent_prose() {
        let out = events(&[
            update(json!({"sessionUpdate":"agent_message_chunk","content":{"text":"root"}})),
            update(
                json!({"sessionUpdate":"agent_message_chunk","content":{"text":"child"},"_meta":{"opencode/child-session":{"id":"child","parentID":"s1","depth":1,"title":"Explore"}}}),
            ),
        ]);
        assert!(
            matches!(&out[0], RunEvent::Text { path, chunk } if path.is_root() && chunk == "root")
        );
        assert!(
            matches!(&out[1], RunEvent::AgentSpawned { path, .. } if *path == AgentPath::root().child("child"))
        );
        assert!(
            matches!(&out[2], RunEvent::Text { path, chunk } if *path == AgentPath::root().child("child") && chunk == "child")
        );
    }

    #[test]
    fn recorded_opencode_turn_draws_one_settled_tool_and_actual_reply_usage() {
        use crate::{
            ProviderId,
            agent::tree::{AgentRun, Node, RunRole, State},
        };
        let mut transcoder = Acp::default();
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::OpenCode, None);
        let mut out = Vec::new();
        for line in include_str!("../../tests/fixtures/streams/opencode_acp.jsonl").lines() {
            transcoder.line(line, &mut out);
        }
        assert_eq!(
            out.iter()
                .filter(|event| matches!(event, RunEvent::Usage { .. }))
                .count(),
            1,
            "context usage_update must not count as spent tokens"
        );
        transcoder.finish(true, Some(0), &mut out);
        for event in out {
            run.apply(event);
        }
        let tools = run
            .root
            .nodes
            .iter()
            .filter_map(|node| {
                if let Node::Tool(tool) = node {
                    Some(tool)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].call, "call_fixture");
        assert_eq!(tools[0].outcome, Some(ToolOutcome::Ok));
        assert_eq!(run.state, State::Done);
        assert_eq!(run.usage().input_tokens, 7622);
        assert_eq!(run.usage().output_tokens, 30);
        assert_eq!(run.usage().cache_tokens, 5632);
        assert!(
            run.root
                .nodes
                .iter()
                .any(|node| matches!(node, Node::Text(text) if text == "DUCKY7319"))
        );
    }

    #[test]
    fn configuration_updates_report_selected_model_without_erasing_session_identity() {
        let out = events(&[update(
            json!({"sessionUpdate":"config_option_update", "configOptions":[{"id":"model","category":"model","currentValue":"openai/gpt-6-luna"}]}),
        )]);
        assert!(
            matches!(out.as_slice(), [RunEvent::Started { session_id: Some(id), model: Some(model) }] if id == "s1" && model.id == "openai/gpt-6-luna")
        );
        assert!(events(&[update(json!({"sessionUpdate":"config_option_update", "configOptions":[{"id":"mode","currentValue":"build"}]}))]).is_empty());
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

    fn usage_update(input: u64, output: u64, cached: u64) -> Value {
        json!({"jsonrpc":"2.0", "method":"session/update", "params":{
            "sessionId":"vibe-test", "update":{"sessionUpdate":"usage_update", "used":99999, "size":200000,
            "_meta":{"promptTokens":input, "completionTokens":output, "cachedTokens":cached}}}})
    }

    #[test]
    fn vibe_streams_cumulative_deltas_and_final_reply_does_not_repeat_them() {
        let out = events(&[
            usage_update(0, 0, 0),
            json!({"method":"session/prompt"}),
            usage_update(120, 17, 40),
            usage_update(120, 17, 40),
            usage_update(220, 25, 60),
            usage_update(120, 17, 40),
            json!({"result":{"stopReason":"end_turn", "usage":{"inputTokens":220,"outputTokens":30}}}),
        ]);
        let mut run = crate::agent::tree::AgentRun::new(
            crate::agent::tree::RunRole::Primary,
            crate::ProviderId::Mistral,
            None,
        );
        let mut streamed = false;
        for event in out {
            if let RunEvent::Usage { ref sample, .. } = event {
                streamed |= sample.input_tokens == 80 && sample.output_tokens == 17;
            }
            run.apply(event);
        }
        assert!(streamed, "usage must appear before the final reply");
        assert_eq!(run.usage().input_tokens, 160);
        assert_eq!(run.usage().output_tokens, 30);
        assert_eq!(run.usage().cache_tokens, 60);
    }

    #[test]
    fn resumed_vibe_excludes_baseline_even_when_initial_notification_is_delayed() {
        for delayed in [false, true] {
            let mut lines = vec![json!({"method":"session/load"})];
            if delayed {
                lines.push(json!({"method":"session/prompt"}));
            }
            lines.push(usage_update(1000, 300, 200));
            if !delayed {
                lines.push(json!({"method":"session/prompt"}));
            }
            lines.push(usage_update(1200, 320, 250));
            lines.push(json!({"result":{"usage":{"inputTokens":1200,"outputTokens":320}}}));
            let out = events(&lines);
            let totals = out
                .iter()
                .filter_map(|event| match event {
                    RunEvent::Usage { sample, .. } => Some(sample),
                    _ => None,
                })
                .fold((0, 0, 0), |sum, sample| {
                    (
                        sum.0 + sample.input_tokens,
                        sum.1 + sample.output_tokens,
                        sum.2 + sample.cache_tokens,
                    )
                });
            assert_eq!(totals, (150, 20, 50));
        }
        assert!(
            events(&[
                json!({"method":"session/load"}),
                json!({"method":"session/prompt"}),
                json!({"result":{"usage":{"inputTokens":1200,"outputTokens":320}}})
            ])
            .is_empty(),
            "a resumed cumulative total without a baseline is unknown"
        );
    }

    #[test]
    fn recorded_vibe_usage_stream_and_resume_count_only_each_turn() {
        for (stream, input, output) in [
            (
                include_str!("../../tests/fixtures/streams/vibe_acp_usage.jsonl"),
                7743,
                98,
            ),
            (
                include_str!("../../tests/fixtures/streams/vibe_acp_usage_resume.jsonl"),
                7854,
                54,
            ),
        ] {
            let mut parser = Acp::default();
            let mut out = Vec::new();
            let mut streamed = false;
            for line in stream.lines() {
                if line.contains("\"stopReason\"") {
                    streamed = out.iter().any(|event| matches!(event, RunEvent::Usage { sample, .. } if sample.input_tokens > 0 && sample.output_tokens > 0));
                }
                parser.line(line, &mut out);
            }
            assert!(streamed, "tokens must arrive before the final reply");
            let mut run = crate::agent::tree::AgentRun::new(
                crate::agent::tree::RunRole::Primary,
                crate::ProviderId::Mistral,
                None,
            );
            for event in out {
                run.apply(event);
            }
            assert_eq!(run.usage().input_tokens, input);
            assert_eq!(run.usage().output_tokens, output);
        }
    }

    #[test]
    fn reported_zero_usage_is_distinct_from_missing_usage() {
        assert!(
            matches!(events(&[json!({"result":{"usage":{"inputTokens":0,"outputTokens":0}}})]).as_slice(), [RunEvent::Usage { sample, .. }] if sample.input_tokens == 0 && sample.output_tokens == 0)
        );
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
