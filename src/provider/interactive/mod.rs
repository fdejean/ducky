//! Transports over which a provider can ask Ducky something mid-turn.
//!
//! Most of what Ducky does with a provider is one-way: send a prompt, read the
//! narration. A few providers can also stop and put a question to the user —
//! "may I run this command?" — and wait for a typed answer before continuing.
//! That needs a back-channel, and a back-channel needs a protocol, so it is a
//! property of the provider's transport rather than of Ducky.
//!
//! [`transport_for`] is the only table of which providers those are. Nothing
//! else in the crate should name a provider to decide this: an adapter asks
//! whether the provider it is running has a transport, and the answer is data.
//!
//! Each child translates its provider's machine protocol into Ducky's typed
//! interaction domain ([`crate::agent::interaction`]) and translates the user's
//! typed response back. No UI code or terminal escape parsing belongs here: a
//! provider that can only be asked by scraping its screen cannot be asked.

pub mod acp;
pub mod claude;
pub mod codex;

use crate::{
    provider::{AgentOutput, EventSink, InteractionReceiver, ProviderId, RunRequest},
    transcode::Transcoder,
};
use anyhow::Result;
use async_trait::async_trait;

/// Forwards whatever the transcoder makes of one line of the provider's stream.
pub(super) fn emit(transcoder: &mut dyn Transcoder, line: &str, events: &Option<EventSink>) {
    let Some(sink) = events else {
        return;
    };
    let mut out = Vec::new();
    transcoder.line(line, &mut out);
    for event in out {
        let _ = sink.send(event);
    }
}

/// Narrates the end of a turn, and hands back the output that ended it.
///
/// [`Transcoder::finish`] is what tells the transcript that a run has stopped.
/// For a one-shot provider the adapter calls it when the process exits, but an
/// interactive transport owns its whole turn, so nothing above it knows the turn
/// is over — only the transport does, and only it can say so.
///
/// This exists because all three transports forgot. Nothing failed: the answer
/// arrived, the tools were drawn, the turn returned. The runs just kept their
/// spinner and their "thinking" label forever, and never printed the footer that
/// says what they cost — a whole conversation of finished work that looked like
/// it was still going. Every transport must end here.
pub(super) fn finish(
    transcoder: &mut dyn Transcoder,
    events: &Option<EventSink>,
    output: AgentOutput,
) -> AgentOutput {
    if let Some(sink) = events {
        let mut out = Vec::new();
        transcoder.finish(output.success, output.exit_code, &mut out);
        for event in out {
            let _ = sink.send(event);
        }
    }
    output
}

/// Runs one turn against a provider that can be asked things.
///
/// The transport owns the whole turn rather than just the question: a provider
/// can only ask mid-run over the same connection it is streaming on, so the two
/// cannot be separated.
#[async_trait]
pub trait InteractiveTransport: Send + Sync {
    /// `interactions` is not optional here, unlike on [`RunRequest`]. A turn with
    /// nobody to answer its questions has no reason to pay for this transport,
    /// and [`transport_for`] is only consulted when a mailbox exists.
    async fn run_turn(
        &self,
        command: &str,
        request: RunRequest<'_>,
        events: Option<EventSink>,
        interactions: InteractionReceiver,
    ) -> Result<AgentOutput>;
}

/// The transport `provider` can be asked over, if it has one.
///
/// Gemini is `None` by decision rather than by capability — it speaks ACP, and
/// [`acp`] would take it. Before adding a `None` here, read the provider's own
/// documentation: "Vibe has no ACP" was once recorded as fact in `AGENTS.md` on
/// the strength of `vibe acp` opening a TUI, when the entry point was simply a
/// different binary that was already installed.
pub fn transport_for(provider: ProviderId) -> Option<&'static dyn InteractiveTransport> {
    match provider {
        ProviderId::Claude => Some(&claude::Claude),
        ProviderId::Codex => Some(&codex::Codex),
        ProviderId::Mistral => Some(&acp::Vibe),
        ProviderId::Gemini => None,
    }
}
