//! `codex app-server`.
//!
//! Codex has two wire formats, and they are not the same one. `codex exec --json`
//! narrates snake_case items (`agent_message`, `command_execution`) on stdout;
//! the app-server narrates camelCase ones (`agentMessage`, `commandExecution`)
//! inside JSON-RPC notifications, and its item set is larger — it echoes the
//! user's own message back as an item, and it streams prose as deltas.
//!
//! Ducky once ran the app-server's notifications through [`super::codex`] on the
//! belief that the payloads matched. They do not, and nothing failed loudly:
//! every unrecognised item simply fell through to "this must be a tool call", so
//! the transcript grew a `✓ userMessage` tool, a `reasoning` tool that span
//! forever, and every command drawn twice — once running, once done. A format
//! this close to another is worth its own transcoder precisely because the
//! difference is invisible until it is rendered.
//!
//! The contract is not guessed at: `codex app-server generate-json-schema --out
//! <dir>` dumps it, and every method and field below comes from there.

use super::Transcoder;
use crate::{
    agent::event::{AgentPath, FileChange, FileEdit, RunEvent, ToolOutcome},
    usage::UsageSample,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct AppServer {
    /// Items whose text already reached the transcript as deltas.
    ///
    /// The app-server streams prose twice: token by token while it is written,
    /// and again whole in the finished item. Both are the real message, so which
    /// one to keep is a choice — deltas win, because they arrive while the user
    /// is watching. The completed item is still the fallback for anything that
    /// never streamed, which is why this is tracked per item rather than assumed
    /// from the item's type.
    streamed: HashSet<String>,
    /// Tool calls already opened by `item/started`.
    ///
    /// Not every tool announces itself before it runs — a web search only ever
    /// arrives finished — so a completed tool nobody opened is opened here. The
    /// set is what keeps that from re-opening the ones that *did* announce.
    started: HashSet<String>,
    /// Thread totals already seen; repeated notifications are snapshots, while
    /// normalized Usage events contain only newly reported tokens.
    usage_totals: HashMap<String, UsageSample>,
}

impl Transcoder for AppServer {
    fn line(&mut self, line: &str, out: &mut Vec<RunEvent>) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(method) = value.get("method").and_then(Value::as_str) else {
            return;
        };
        // A request has an id and is answered by the transport, not narrated.
        if value.get("id").is_some() {
            return;
        }
        let params = value.get("params").unwrap_or(&Value::Null);
        let root = AgentPath::root();

        match method {
            "thread/started" => out.push(RunEvent::Started {
                session_id: params
                    .pointer("/thread/id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                model: None,
            }),
            "item/agentMessage/delta" => {
                if let Some(chunk) = self.delta(params) {
                    out.push(RunEvent::Text { path: root, chunk });
                }
            }
            // Reasoning reaches the app-server as a summary and, separately, as
            // the raw text behind it. Both are thinking, and Ducky draws thinking
            // as one stream.
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                if let Some(chunk) = self.delta(params) {
                    out.push(RunEvent::Reasoning { path: root, chunk });
                }
            }
            "item/started" => {
                let Some(item) = params.get("item") else {
                    return;
                };
                if let Some((call, name, summary)) = tool(item) {
                    self.started.insert(call.clone());
                    out.push(RunEvent::ToolStarted {
                        path: root,
                        call,
                        name,
                        summary,
                    });
                }
            }
            "item/completed" => {
                let Some(item) = params.get("item") else {
                    return;
                };
                self.completed(item, out);
            }
            // `last` is the latest model response, `total` is the thread.
            // Start with last to exclude resumed history, then use changes in
            // total so repeated snapshots and multiple model calls are safe.
            "thread/tokenUsage/updated" => {
                if let Some(last) = params.pointer("/tokenUsage/last") {
                    let read = |value: &Value| {
                        let field =
                            |key| value.get(key).and_then(Value::as_u64).unwrap_or_default();
                        UsageSample {
                            input_tokens: field("inputTokens"),
                            output_tokens: field("outputTokens"),
                            cache_tokens: field("cachedInputTokens"),
                            ..UsageSample::default()
                        }
                    };
                    let mut sample = read(last);
                    if let Some(total) = params.pointer("/tokenUsage/total") {
                        let total = read(total);
                        let thread = params
                            .get("threadId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        if let Some(previous) = self.usage_totals.insert(thread, total.clone()) {
                            sample.input_tokens =
                                total.input_tokens.saturating_sub(previous.input_tokens);
                            sample.output_tokens =
                                total.output_tokens.saturating_sub(previous.output_tokens);
                            sample.cache_tokens =
                                total.cache_tokens.saturating_sub(previous.cache_tokens);
                        }
                    }
                    // Codex input includes cached tokens; the shared sample
                    // keeps those separate so the footer adds each only once.
                    sample.input_tokens = sample.input_tokens.saturating_sub(sample.cache_tokens);
                    if sample.input_tokens > 0
                        || sample.output_tokens > 0
                        || sample.cache_tokens > 0
                    {
                        out.push(RunEvent::Usage { path: root, sample });
                    }
                }
            }
            _ => {}
        }
    }
}

impl AppServer {
    /// A streamed chunk, remembering that its item has now spoken for itself.
    fn delta(&mut self, params: &Value) -> Option<String> {
        let delta = params.get("delta").and_then(Value::as_str)?;
        if let Some(item) = params.get("itemId").and_then(Value::as_str) {
            self.streamed.insert(item.to_owned());
        }
        (!delta.is_empty()).then(|| delta.to_owned())
    }

    fn completed(&mut self, item: &Value, out: &mut Vec<RunEvent>) {
        let root = AgentPath::root();
        let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
        let spoken = self.streamed.contains(id);
        match item.get("type").and_then(Value::as_str) {
            // Ducky sent this one. Echoing the user's own prompt back at them as
            // part of the answer is noise.
            Some("userMessage" | "hookPrompt") => {}
            Some("agentMessage" | "plan") => {
                if let Some(chunk) = text(item.get("text")).filter(|_| !spoken) {
                    out.push(RunEvent::Text { path: root, chunk });
                }
            }
            Some("reasoning") => {
                if spoken {
                    return;
                }
                // The summary is what the model chose to show; the content is the
                // thinking behind it. Prefer the summary and fall back.
                let chunk = joined(item.get("summary")).or_else(|| joined(item.get("content")));
                if let Some(chunk) = chunk {
                    out.push(RunEvent::Reasoning { path: root, chunk });
                }
            }
            _ => {
                let Some((call, name, summary)) = tool(item) else {
                    return;
                };
                if self.started.insert(call.clone()) {
                    out.push(RunEvent::ToolStarted {
                        path: root.clone(),
                        call: call.clone(),
                        name,
                        summary,
                    });
                }
                // Only on completion: a `fileChange` announced at `item/started`
                // has not happened yet, and reporting an edit before it lands
                // would show the user a change that may still be declined.
                out.extend(edits(item).into_iter().map(|edit| RunEvent::FileEdited {
                    path: root.clone(),
                    edit,
                }));
                out.push(RunEvent::ToolFinished {
                    path: root,
                    call,
                    outcome: outcome(item),
                });
            }
        }
    }
}

/// Whether a finished item did what it was asked to.
///
/// A declined command is a command that did not run, so it is not a success —
/// the transcript has to show the user's own refusal taking effect.
fn outcome(item: &Value) -> ToolOutcome {
    let failed = matches!(
        item.get("status").and_then(Value::as_str),
        Some("failed" | "declined")
    ) || item
        .get("exitCode")
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 0);
    if failed {
        ToolOutcome::Failed
    } else {
        ToolOutcome::Ok
    }
}

/// The app-server's items that are tool calls, and what to call them.
///
/// The model's own voice is not a tool, and neither is the user's. Returning
/// `None` for those is the whole point of this function: the fallback arm draws
/// anything it does not recognise as a tool, which is right for a Codex that
/// grows a new one and very wrong for a message.
fn tool(item: &Value) -> Option<(String, String, String)> {
    let call = item.get("id").and_then(Value::as_str)?.to_owned();
    let kind = item.get("type").and_then(Value::as_str)?;
    let (name, summary) = match kind {
        "userMessage" | "hookPrompt" | "agentMessage" | "reasoning" | "plan" => return None,
        "commandExecution" => ("bash", text(item.get("command"))),
        "fileChange" => ("edit", paths(item.get("changes"))),
        "mcpToolCall" => ("mcp", pair(item, "server", "tool")),
        "dynamicToolCall" => ("tool", pair(item, "namespace", "tool")),
        "webSearch" => (
            "search",
            text(item.get("query")).or_else(|| text(item.pointer("/action/query"))),
        ),
        "imageView" => ("view", text(item.get("path"))),
        "subAgentActivity" => ("agent", text(item.get("agentPath"))),
        // An item Ducky has never heard of is still something Codex did, so it is
        // shown under its own name rather than dropped.
        other => (other, None),
    };
    Some((
        call,
        name.to_owned(),
        summary.unwrap_or_else(|| kind.to_owned()),
    ))
}

fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|text| !text.is_empty())
}

/// The app-server's string arrays: reasoning summaries and content.
fn joined(value: Option<&Value>) -> Option<String> {
    let parts = value?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// The files a `fileChange` item changed.
///
/// Codex is the one provider that hands over a real unified diff, so this is the
/// only place Ducky gets a change it does not have to reconstruct. A change
/// without a diff is still reported — the file was touched, and saying so with
/// nothing to show beats not saying it.
fn edits(item: &Value) -> Vec<FileEdit> {
    if item.get("type").and_then(Value::as_str) != Some("fileChange") {
        return Vec::new();
    }
    let Some(changes) = item.get("changes").and_then(Value::as_array) else {
        return Vec::new();
    };
    changes
        .iter()
        .filter_map(|change| {
            let file = text(change.get("path"))?;
            let kind = change.get("kind").and_then(Value::as_str);
            let diff = text(change.get("diff"));
            let change = match (kind, diff) {
                (Some("delete"), _) => FileChange::Deleted,
                (_, Some(diff)) => FileChange::Patch(diff),
                // Touched, with nothing to show for it.
                (_, None) => FileChange::Patch(String::new()),
            };
            Some(FileEdit { file, change })
        })
        .collect()
}

fn paths(changes: Option<&Value>) -> Option<String> {
    let paths = changes?
        .as_array()?
        .iter()
        .filter_map(|change| change.get("path").and_then(Value::as_str))
        .collect::<Vec<_>>();
    (!paths.is_empty()).then(|| paths.join(", "))
}

fn pair(item: &Value, first: &str, second: &str) -> Option<String> {
    match (text(item.get(first)), text(item.get(second))) {
        (Some(first), Some(second)) => Some(format!("{first}.{second}")),
        (first, second) => first.or(second),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn events(lines: &[Value]) -> Vec<RunEvent> {
        let mut out = Vec::new();
        let mut transcoder = AppServer::default();
        for line in lines {
            transcoder.line(&line.to_string(), &mut out);
        }
        out
    }

    fn note(method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "method": method, "params": params})
    }

    fn item(method: &str, item: Value) -> Value {
        note(
            method,
            json!({"threadId": "t", "turnId": "u", "item": item,
                   "startedAtMs": 0, "completedAtMs": 1}),
        )
    }

    fn tools(events: &[RunEvent]) -> Vec<(String, String, Option<ToolOutcome>)> {
        let mut tools: Vec<(String, String, Option<ToolOutcome>)> = Vec::new();
        for event in events {
            match event {
                RunEvent::ToolStarted { name, summary, .. } => {
                    tools.push((name.clone(), summary.clone(), None))
                }
                RunEvent::ToolFinished { outcome, .. } => {
                    if let Some(last) = tools.last_mut() {
                        last.2 = Some(*outcome);
                    }
                }
                _ => {}
            }
        }
        tools
    }

    /// The regression, and the reason this transcoder exists. A command that
    /// announces itself and then finishes is *one* tool call. Running the
    /// app-server through the `exec --json` transcoder drew it twice — the first
    /// copy spinning forever, because the completed item re-opened it under the
    /// same id instead of closing it.
    #[test]
    fn a_command_that_starts_and_completes_is_one_tool_call() {
        let out = events(&[
            item(
                "item/started",
                json!({"id": "i1", "type": "commandExecution",
                       "command": "rm -f doomed.txt", "status": "inProgress"}),
            ),
            item(
                "item/completed",
                json!({"id": "i1", "type": "commandExecution",
                       "command": "rm -f doomed.txt", "status": "completed", "exitCode": 0}),
            ),
        ]);
        assert_eq!(
            tools(&out),
            vec![(
                "bash".to_owned(),
                "rm -f doomed.txt".to_owned(),
                Some(ToolOutcome::Ok)
            )]
        );
    }

    /// A web search never announces itself, so the completed item has to open it
    /// or it would be drawn as a tool that finished without ever starting.
    #[test]
    fn a_tool_that_only_ever_arrives_finished_is_still_drawn() {
        let out = events(&[item(
            "item/completed",
            json!({"id": "w1", "type": "webSearch", "query": "ratatui scroll"}),
        )]);
        assert_eq!(
            tools(&out),
            vec![(
                "search".to_owned(),
                "ratatui scroll".to_owned(),
                Some(ToolOutcome::Ok)
            )]
        );
    }

    /// These are the model's voice and the user's. Drawing them as tool calls put
    /// a `✓ userMessage` and a permanently spinning `reasoning` in the
    /// transcript.
    #[test]
    fn messages_and_thinking_are_never_tool_calls() {
        let out = events(&[
            item(
                "item/started",
                json!({"id": "u1", "type": "userMessage",
                       "content": [{"type": "text", "text": "hi"}]}),
            ),
            item(
                "item/completed",
                json!({"id": "u1", "type": "userMessage",
                       "content": [{"type": "text", "text": "hi"}]}),
            ),
            item("item/started", json!({"id": "r1", "type": "reasoning"})),
            item(
                "item/started",
                json!({"id": "a1", "type": "agentMessage", "text": ""}),
            ),
        ]);
        assert!(tools(&out).is_empty(), "{out:?}");
        assert!(
            !out.iter()
                .any(|event| matches!(event, RunEvent::Text { chunk, .. } if chunk == "hi")),
            "the user's own prompt is not the agent's answer: {out:?}"
        );
    }

    /// Prose streams as deltas and then arrives again, whole, in the finished
    /// item. Keeping both would print the answer twice.
    #[test]
    fn a_message_that_streamed_is_not_repeated_when_it_completes() {
        let out = events(&[
            note(
                "item/agentMessage/delta",
                json!({"itemId": "a1", "delta": "Done. ", "threadId": "t", "turnId": "u"}),
            ),
            note(
                "item/agentMessage/delta",
                json!({"itemId": "a1", "delta": "Removed it.", "threadId": "t", "turnId": "u"}),
            ),
            item(
                "item/completed",
                json!({"id": "a1", "type": "agentMessage", "text": "Done. Removed it."}),
            ),
        ]);
        let prose = out
            .iter()
            .filter_map(|event| match event {
                RunEvent::Text { chunk, .. } => Some(chunk.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(prose, "Done. Removed it.");
    }

    /// A message that never streamed still has to be shown, which is why the
    /// completed item is a fallback rather than dead code.
    #[test]
    fn a_message_that_never_streamed_is_taken_from_the_finished_item() {
        let out = events(&[item(
            "item/completed",
            json!({"id": "a1", "type": "agentMessage", "text": "All done."}),
        )]);
        assert!(matches!(
            out.as_slice(),
            [RunEvent::Text { chunk, .. }] if chunk == "All done."
        ));
    }

    #[test]
    fn thinking_is_reasoning_rather_than_prose() {
        let out = events(&[item(
            "item/completed",
            json!({"id": "r1", "type": "reasoning",
                   "summary": ["Checking the file", "Then deleting it"], "content": []}),
        )]);
        assert!(matches!(
            out.as_slice(),
            [RunEvent::Reasoning { chunk, .. }]
                if chunk == "Checking the file\nThen deleting it"
        ));
    }

    /// A command the user declined did not run. Reporting it green would show
    /// their own refusal as a success.
    #[test]
    fn a_declined_command_is_not_a_success() {
        let out = events(&[item(
            "item/completed",
            json!({"id": "c1", "type": "commandExecution",
                   "command": "rm -rf /", "status": "declined"}),
        )]);
        assert_eq!(tools(&out)[0].2, Some(ToolOutcome::Failed));
    }

    #[test]
    fn a_nonzero_exit_is_a_failed_command() {
        let out = events(&[item(
            "item/completed",
            json!({"id": "c1", "type": "commandExecution",
                   "command": "false", "status": "completed", "exitCode": 1}),
        )]);
        assert_eq!(tools(&out)[0].2, Some(ToolOutcome::Failed));
    }

    fn edits_of(out: &[RunEvent]) -> Vec<&FileEdit> {
        out.iter()
            .filter_map(|event| match event {
                RunEvent::FileEdited { edit, .. } => Some(edit),
                _ => None,
            })
            .collect()
    }

    /// Codex is the only provider that hands over a real unified diff, so this
    /// is the one place a change arrives complete rather than reconstructed.
    #[test]
    fn a_file_change_carries_the_diff_codex_made() {
        let out = events(&[item(
            "item/completed",
            json!({"id": "f1", "type": "fileChange", "status": "completed",
                   "changes": [{"path": "src/main.rs", "kind": "update",
                                "diff": "@@ -1 +1 @@\n-old\n+new"}]}),
        )]);
        let edits = edits_of(&out);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].file, "src/main.rs");
        assert_eq!(
            edits[0].change,
            FileChange::Patch("@@ -1 +1 @@\n-old\n+new".into())
        );
    }

    #[test]
    fn a_deleted_file_is_a_deletion_rather_than_an_empty_patch() {
        let out = events(&[item(
            "item/completed",
            json!({"id": "f1", "type": "fileChange", "status": "completed",
                   "changes": [{"path": "src/gone.rs", "kind": "delete"}]}),
        )]);
        assert_eq!(edits_of(&out)[0].change, FileChange::Deleted);
    }

    /// An edit announced before it runs has not happened, and Codex asks about
    /// some of them. Showing the change at that point would show the user a diff
    /// they may be about to decline.
    #[test]
    fn an_edit_is_reported_when_it_lands_rather_than_when_it_is_announced() {
        let out = events(&[item(
            "item/started",
            json!({"id": "f1", "type": "fileChange",
                   "changes": [{"path": "src/main.rs", "kind": "update", "diff": "@@"}]}),
        )]);
        assert!(edits_of(&out).is_empty(), "started is not landed");
    }

    #[test]
    fn a_file_change_names_the_files_it_touched() {
        let out = events(&[item(
            "item/completed",
            json!({"id": "f1", "type": "fileChange", "status": "completed",
                   "changes": [{"path": "src/main.rs", "kind": "update", "diff": "@@"},
                               {"path": "src/lib.rs", "kind": "add", "diff": "@@"}]}),
        )]);
        assert_eq!(edits_of(&out).len(), 2, "one edit per file, not per call");
        assert_eq!(
            tools(&out)[0],
            (
                "edit".to_owned(),
                "src/main.rs, src/lib.rs".to_owned(),
                Some(ToolOutcome::Ok)
            )
        );
    }

    /// The turn's tokens, not the thread's. `total` grows with every turn, so
    /// billing it each time would charge the whole conversation over and over.
    #[test]
    fn usage_is_the_tokens_this_turn_spent() {
        let out = events(&[note(
            "thread/tokenUsage/updated",
            json!({"threadId": "t", "turnId": "u", "tokenUsage": {
                "last": {"inputTokens": 120, "outputTokens": 34, "cachedInputTokens": 90,
                         "reasoningOutputTokens": 12, "totalTokens": 154},
                "total": {"inputTokens": 9999, "outputTokens": 9999, "cachedInputTokens": 9999,
                          "reasoningOutputTokens": 0, "totalTokens": 19998}}}),
        )]);
        let sample = out
            .into_iter()
            .find_map(|event| match event {
                RunEvent::Usage { sample, .. } => Some(sample),
                _ => None,
            })
            .expect("the app-server reports tokens as it goes");
        assert_eq!(sample.input_tokens, 30);
        assert_eq!(sample.output_tokens, 34);
        assert_eq!(sample.cache_tokens, 90);
    }

    #[test]
    fn cumulative_usage_notifications_add_only_new_tokens() {
        let update = |input, output, last_input, last_output| {
            note(
                "thread/tokenUsage/updated",
                json!({
                    "threadId":"resumed", "turnId":"turn", "tokenUsage": {
                        "last":{"inputTokens":last_input,"outputTokens":last_output},
                        "total":{"inputTokens":input,"outputTokens":output}
                    }
                }),
            )
        };
        let out = events(&[
            update(1000, 500, 100, 10),
            update(1000, 500, 100, 10),
            update(1000, 510, 100, 20),
            // A second model call can have a smaller `last`; thread growth
            // still reports its complete new usage without losing or replaying.
            update(1040, 515, 40, 5),
        ]);
        let mut run = crate::agent::tree::AgentRun::new(
            crate::agent::tree::RunRole::Primary,
            crate::ProviderId::Codex,
            None,
        );
        for event in out {
            run.apply(event);
        }
        assert_eq!(run.usage().input_tokens, 140);
        assert_eq!(run.usage().output_tokens, 25);
    }

    #[test]
    fn the_thread_id_is_the_resumable_session() {
        let out = events(&[note(
            "thread/started",
            json!({"thread": {"id": "0199-abc", "cwd": "/tmp"}}),
        )]);
        assert!(matches!(
            out.as_slice(),
            [RunEvent::Started { session_id, .. }] if session_id.as_deref() == Some("0199-abc")
        ));
    }

    /// A request is the transport's to answer. Narrating it here would draw an
    /// approval prompt as if it were something the agent had already done.
    #[test]
    fn requests_and_unknown_notifications_are_not_narration() {
        assert!(
            events(&[
                json!({"jsonrpc": "2.0", "id": 7, "method": "item/commandExecution/requestApproval",
                       "params": {"item": {"id": "c1", "type": "commandExecution"}}}),
                json!({"jsonrpc": "2.0", "id": 1, "result": {}}),
                note("thread/name/updated", json!({"name": "something"})),
            ])
            .is_empty()
        );
    }
}
