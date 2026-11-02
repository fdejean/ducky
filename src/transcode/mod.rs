//! Translation from each provider's stdout into [`RunEvent`].
//!
//! This is the only layer that knows what a provider's JSON looks like. Each
//! transcoder is a state machine over the provider's line-delimited output,
//! because a stream only becomes a tree once earlier lines are remembered: a
//! tool call is just a tool call until something claims it as a parent.

mod acp;
mod claude;
mod codex;
mod codex_app_server;
mod cursor;
mod opencode;
mod vibe;

use crate::{agent::event::RunEvent, provider::ProviderId};

/// Turns one provider's output stream into Ducky's narration.
///
/// `line` is called for every line the provider writes to stdout, in order, and
/// `finish` once the process exits. Both append rather than return so that one
/// provider line can expand into several events — a Claude message carrying
/// text, a tool call, and token counts is one line but three events.
pub trait Transcoder: Send {
    fn line(&mut self, line: &str, out: &mut Vec<RunEvent>);

    fn stderr(&mut self, line: &str, out: &mut Vec<RunEvent>) {
        out.push(RunEvent::Note(line.to_owned()));
    }

    fn finish(&mut self, success: bool, exit_code: Option<i32>, out: &mut Vec<RunEvent>) {
        out.push(RunEvent::Finished { success, exit_code });
    }
}

/// The transcoder for a provider's *own* stdout format.
pub fn for_provider(provider: ProviderId) -> Box<dyn Transcoder> {
    match provider {
        ProviderId::Claude => Box::new(claude::Claude::default()),
        ProviderId::Codex => Box::new(codex::Codex),
        ProviderId::Mistral => Box::new(vibe::Vibe),
        ProviderId::OpenCode => Box::new(opencode::OpenCode::default()),
        ProviderId::Cursor => Box::new(cursor::Cursor::default()),
    }
}

/// The transcoder for the Agent Client Protocol.
///
/// Not keyed by provider, because ACP is a standard: a provider speaks it or it
/// does not, and the ones that do all sound the same. Vibe reaches it through
/// `vibe-acp`, which emits ACP rather than its own `--output streaming` format —
/// so which transcoder a Vibe turn needs depends on how it was run, and that is
/// the transport's business rather than the provider's.
pub fn acp() -> Box<dyn Transcoder> {
    Box::new(acp::Acp::default())
}

/// The transcoder for `codex app-server`'s JSON-RPC notifications.
///
/// Separate from [`for_provider`]'s Codex, which reads `codex exec --json`. The
/// two look alike enough to be mistaken for one — both narrate "items" — but the
/// app-server's are camelCase, include the user's own message, and stream prose
/// as deltas. Feeding one to the other loses nothing loudly; it just draws
/// nonsense. Which transcoder a Codex turn needs depends on how it was run, and
/// that is the transport's business rather than the provider's.
pub fn codex_app_server() -> Box<dyn Transcoder> {
    Box::new(codex_app_server::AppServer::default())
}

/// Collect every event a recorded stream produces. Used by the fixture tests and
/// by any caller that wants a whole run rather than a live feed.
/// Replay a provider's recorded wire format through the same stream parser used
/// live. Its CLI stdout and ACP output are different protocols.
pub(crate) fn normalized_output(
    provider: ProviderId,
    events: &[crate::provider::AgentEvent],
) -> Vec<RunEvent> {
    use crate::provider::AgentEvent;
    let is_acp = events
        .iter()
        .any(|event| matches!(event, AgentEvent::Json(value) if value.get("jsonrpc").is_some()));
    let mut transcoder = if is_acp {
        acp()
    } else {
        for_provider(provider)
    };
    let mut normalized = Vec::new();
    for event in events {
        match event {
            AgentEvent::Json(value) => transcoder.line(&value.to_string(), &mut normalized),
            AgentEvent::Text(text) => transcoder.line(text, &mut normalized),
            AgentEvent::Stderr(_) => {}
        }
    }
    normalized
}

#[cfg(test)]
pub fn transcode_all(provider: ProviderId, stream: &str) -> Vec<RunEvent> {
    let mut transcoder = for_provider(provider);
    let mut events = Vec::new();
    for line in stream.lines() {
        transcoder.line(line, &mut events);
    }
    transcoder.finish(true, Some(0), &mut events);
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::event::AgentPath;

    /// Every provider must at least narrate the assistant's prose, or the
    /// transcript is empty no matter how good the tree is.
    #[test]
    fn every_provider_yields_the_assistant_answer() {
        for (provider, fixture, expected) in [
            (
                ProviderId::Claude,
                include_str!("../../tests/fixtures/streams/claude_subagent.jsonl"),
                "Explore agent found three functions",
            ),
            (
                ProviderId::Codex,
                include_str!("../../tests/fixtures/streams/codex_tool.jsonl"),
                "pick_provider",
            ),
            (
                ProviderId::Mistral,
                include_str!("../../tests/fixtures/streams/vibe_tool.jsonl"),
                "pick_provider",
            ),
        ] {
            let events = transcode_all(provider, fixture);
            let text = events
                .iter()
                .filter_map(|event| match event {
                    RunEvent::Text { path, chunk } if path.is_root() => Some(chunk.as_str()),
                    _ => None,
                })
                .collect::<String>();
            assert!(
                text.contains(expected),
                "{provider} lost the answer; root text was {text:?}"
            );
        }
    }

    /// The prompt Ducky sent, the provider's system prompt, and tool results are
    /// not the assistant talking. Leaking them into the transcript is what the
    /// old text-flattening display did.
    #[test]
    fn no_provider_echoes_the_prompt_or_its_own_scaffolding_as_assistant_text() {
        for (provider, fixture) in [
            (
                ProviderId::Claude,
                include_str!("../../tests/fixtures/streams/claude_subagent.jsonl"),
            ),
            (
                ProviderId::Mistral,
                include_str!("../../tests/fixtures/streams/vibe_tool.jsonl"),
            ),
        ] {
            let text = transcode_all(provider, fixture)
                .iter()
                .filter_map(|event| match event {
                    RunEvent::Text { chunk, .. } => Some(chunk.clone()),
                    _ => None,
                })
                .collect::<String>();
            assert!(
                !text.contains("List the function names defined in src/router.py"),
                "{provider} echoed the user prompt as assistant text: {text:?}"
            );
            assert!(
                !text.contains("You are Mistral Vibe"),
                "{provider} echoed its system prompt into the transcript"
            );
        }
    }

    /// Providers without sub-agents must still produce a well-formed run: all
    /// text on the root agent, and no orphaned tool calls.
    #[test]
    fn providers_without_subagents_stay_flat() {
        for (provider, fixture) in [
            (
                ProviderId::Codex,
                include_str!("../../tests/fixtures/streams/codex_tool.jsonl"),
            ),
            (
                ProviderId::Mistral,
                include_str!("../../tests/fixtures/streams/vibe_tool.jsonl"),
            ),
        ] {
            let events = transcode_all(provider, fixture);
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, RunEvent::AgentSpawned { .. })),
                "{provider} does not have sub-agents yet"
            );
            assert!(
                events
                    .iter()
                    .all(|event| event.path().is_none_or(AgentPath::is_root)),
                "{provider} put an event outside the root agent"
            );
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, RunEvent::ToolStarted { .. })),
                "{provider} ran a tool and it should be visible"
            );
        }
    }
}
