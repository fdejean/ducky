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
mod cursor;
mod process;

use crate::{
    agent::{
        event::{AgentPath, RunEvent},
        interaction::{InteractionRequest, InteractionResponse},
    },
    provider::{AgentOutput, EventSink, InteractionReceiver, ProviderId, RunRequest},
    transcode::Transcoder,
};
use anyhow::Result;
use async_trait::async_trait;

/// Why a question came back without an answer.
///
/// These are the cases `AGENTS.md` names, and every one of them means refuse.
/// They are an enum rather than an `Option` because Claude's protocol carries
/// a reason back to the provider, and "the turn was cancelled" is a better
/// thing to tell it than "no".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unanswered {
    /// The turn has no interaction channel. Nobody could have answered.
    NobodyWatching,
    /// The mailbox closed: the UI is gone and the turn was cancelled.
    Cancelled,
}

impl Unanswered {
    /// What to tell a provider that expects a reason.
    pub(super) fn why(self) -> &'static str {
        match self {
            Self::NobodyWatching => "no one is watching this turn",
            Self::Cancelled => "the turn was cancelled",
        }
    }
}

/// Puts `request` to the user, and waits for the answer to *that* question.
///
/// This is the whole of **"a question nobody can answer is declined, never
/// guessed"** — the rule this module exists to keep. It was written out three
/// times, once per transport, which is three chances to get the one bug that
/// lets an agent do what the user never agreed to.
///
/// Only the *policy* lives here. How to refuse is a protocol detail and stays
/// with the transport: Claude carries a reason, ACP picks its reject option,
/// Codex sends the response `declined` builds. What they must agree on is
/// *when*, and an `Err` from here is the only correct input to any of them.
///
/// It never returns an answer to a different question. An answer whose id does
/// not match is an answer to something the user was shown earlier, and applying
/// it here would approve an operation they never saw — so it is dropped on the
/// floor and the wait goes on. Dropped rather than treated as a refusal: this
/// question is still open on the user's screen, and declining it behind their
/// back would leave that dialog standing, so that the answer they then gave it
/// arrived as the stray for the *next* question, and so on down the turn.
pub(super) async fn ask(
    request: &InteractionRequest,
    events: &Option<EventSink>,
    interactions: &Option<InteractionReceiver>,
) -> Result<InteractionResponse, Unanswered> {
    let (Some(sink), Some(interactions)) = (events, interactions) else {
        return Err(Unanswered::NobodyWatching);
    };
    if sink
        .send(RunEvent::InteractionRequested {
            path: AgentPath::root(),
            request: request.clone(),
        })
        .is_err()
    {
        return Err(Unanswered::Cancelled);
    }
    let mut interactions = interactions.lock().await;
    loop {
        let Some(response) = interactions.recv().await else {
            return Err(Unanswered::Cancelled);
        };
        if response.id() == &request.id {
            return Ok(response);
        }
    }
}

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
    /// nobody to answer receives a closed mailbox that declines questions.
    /// Structured image input also uses this transport for read-only reviewers.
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
/// Before adding a `None` here, read the provider's own documentation: "Vibe has no
/// ACP" was once recorded as fact in `AGENTS.md` on the strength of `vibe acp`
/// opening a TUI, when the entry point was simply a different binary that was
/// already installed.
pub fn transport_for(provider: ProviderId) -> Option<&'static dyn InteractiveTransport> {
    match provider {
        ProviderId::Claude => Some(&claude::Claude),
        ProviderId::Codex => Some(&codex::Codex),
        ProviderId::Mistral => Some(&acp::Vibe),
        ProviderId::OpenCode => Some(&acp::OpenCode),
        ProviderId::Cursor => Some(&acp::Cursor),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::interaction::{ApprovalDecision, InteractionId, InteractionKind};
    use tokio::sync::{Mutex as AsyncMutex, mpsc};

    fn approval() -> InteractionRequest {
        InteractionRequest {
            id: InteractionId("req-1".into()),
            kind: InteractionKind::Approval {
                title: "Approve command?".into(),
                detail: "rm -rf /".into(),
                allow_session: true,
            },
        }
    }

    fn mailbox() -> (
        mpsc::UnboundedSender<InteractionResponse>,
        Option<InteractionReceiver>,
    ) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (sender, Some(std::sync::Arc::new(AsyncMutex::new(receiver))))
    }

    /// A turn with no interaction channel cannot ask anybody anything, so the
    /// question is not put and the caller is told why. Every transport turns
    /// this into a refusal.
    ///
    /// This is the case the `#[ignore]`d live tests cover — and being ignored,
    /// they do not run. It is checkable here without a provider at all, because
    /// nothing about it is provider-specific.
    #[tokio::test]
    async fn a_question_nobody_is_listening_to_is_not_answered() {
        let (_sender, interactions) = mailbox();

        assert_eq!(
            ask(&approval(), &None, &interactions).await,
            Err(Unanswered::NobodyWatching),
            "a turn with no event sink got an answer from somewhere"
        );

        let (sink, _events) = mpsc::unbounded_channel();
        assert_eq!(
            ask(&approval(), &Some(sink), &None).await,
            Err(Unanswered::NobodyWatching),
            "a turn with no mailbox got an answer from somewhere"
        );
    }

    /// The UI is gone: the user cancelled the turn while the provider was
    /// waiting on them. Nobody will ever answer, so the question is refused
    /// rather than left to block the turn forever.
    #[tokio::test]
    async fn a_cancelled_turn_answers_nothing() {
        let (sink, _events) = mpsc::unbounded_channel();
        let (sender, interactions) = mailbox();

        // The UI hanging up is the sender being dropped.
        drop(sender);

        assert_eq!(
            ask(&approval(), &Some(sink), &interactions).await,
            Err(Unanswered::Cancelled)
        );
    }

    #[tokio::test]
    async fn a_disconnected_screen_does_not_wait_for_an_answer_it_cannot_request() {
        let (sink, events) = mpsc::unbounded_channel();
        drop(events);
        let (_sender, interactions) = mailbox();
        let result = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            ask(&approval(), &Some(sink), &interactions),
        )
        .await
        .expect("a closed screen must not leave a provider waiting forever");
        assert_eq!(result, Err(Unanswered::Cancelled));
    }

    /// The one that matters most. An answer whose id does not match the question
    /// is never applied to it, because that would approve an operation the user
    /// never saw — they approved a *different* one. It is dropped, and the
    /// question stays open until the answer to *it* arrives.
    #[tokio::test]
    async fn an_answer_to_a_different_question_is_not_an_answer() {
        let (sink, _events) = mpsc::unbounded_channel();
        let (sender, interactions) = mailbox();

        sender
            .send(InteractionResponse::Approval {
                id: InteractionId("some-other-request".into()),
                decision: ApprovalDecision::ApproveOnce,
            })
            .unwrap();
        sender
            .send(InteractionResponse::Approval {
                id: InteractionId("req-1".into()),
                decision: ApprovalDecision::Decline,
            })
            .unwrap();

        let response = ask(&approval(), &Some(sink), &interactions)
            .await
            .expect("the question is answered once its own answer arrives");
        assert_eq!(
            response,
            InteractionResponse::Approval {
                id: InteractionId("req-1".into()),
                decision: ApprovalDecision::Decline,
            },
            "an approval for another question was accepted for this one"
        );
    }

    /// A stray answer must not decline the question either: the dialog for it
    /// is still on screen, and a question refused behind the user's back turns
    /// the answer they go on to give into the stray for the next one.
    #[tokio::test]
    async fn a_stray_answer_leaves_the_question_open_rather_than_declining_it() {
        let (sink, _events) = mpsc::unbounded_channel();
        let (sender, interactions) = mailbox();

        sender
            .send(InteractionResponse::Approval {
                id: InteractionId("some-other-request".into()),
                decision: ApprovalDecision::ApproveOnce,
            })
            .unwrap();

        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                ask(&approval(), &Some(sink), &interactions),
            )
            .await
            .is_err(),
            "the question was settled by an answer to a different one"
        );
    }

    /// The ordinary path: the question reaches the UI, and the answer to *that*
    /// question comes back.
    #[tokio::test]
    async fn the_answer_to_the_question_asked_is_the_one_returned() {
        let (sink, mut events) = mpsc::unbounded_channel();
        let (sender, interactions) = mailbox();

        sender
            .send(InteractionResponse::Approval {
                id: InteractionId("req-1".into()),
                decision: ApprovalDecision::ApproveOnce,
            })
            .unwrap();

        let response = ask(&approval(), &Some(sink), &interactions)
            .await
            .expect("the matching answer is accepted");
        assert_eq!(response.id(), &InteractionId("req-1".into()));

        // The user was actually shown the question, rather than it being
        // answered on their behalf.
        assert!(
            matches!(
                events.try_recv(),
                Ok(RunEvent::InteractionRequested { request, .. }) if request == approval()
            ),
            "the question was answered without ever being put to the user"
        );
    }
}
