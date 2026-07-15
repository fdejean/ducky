//! A Ducky conversation: the thing a user is actually having.
//!
//! This is deliberately *not* a provider conversation. A provider's own session
//! holds only the turns that provider served, and Ducky moves a conversation
//! between providers — when one runs out of quota, when the user locks another,
//! when a reviewer joins. So the conversation Ducky is having is a thing in its
//! own right, and it is the one that gets stored (see [`crate::store`]) and read
//! back (see [`crate::history`] for the *other* kind of restore, from a
//! provider's store).
//!
//! Two consequences follow, and they are the whole point of this module:
//!
//! - **Nothing is lost when the provider changes.** A provider that never served
//!   this conversation cannot resume anything, so it is given the conversation as
//!   text instead. [`Conversation::continue_with`] is the one place that decides
//!   between those two, and it decides it per provider.
//! - **Prompt assembly is domain work, not interface work.** The UI used to build
//!   the replayed transcript itself, which meant only a human pressing Enter could
//!   start a turn. The orchestrator now builds it, so it can also start one on its
//!   own — which is what a quota failover is.

use crate::{
    agent::tree::{AgentRun, RunRole},
    history::{ChatMessage, ChatRole, ChatTranscript, TRANSCRIPT_PREAMBLE},
    provider::ProviderId,
    provider::approval::ApprovalMode,
    provider::catalog::SelectionMode,
    provider::metadata::ModelIdentity,
    routing::ReviewMode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Turns replayed to a provider that cannot resume the conversation itself.
/// Enough for the recent context to survive a failover; not so much that a long
/// conversation is re-sent in full on every switch.
const REPLAYED_TURNS: usize = 20;

/// One user message and everything Ducky ran to answer it.
///
/// The runs are kept whole — tools, sub-agents, tokens and all — because a
/// restored conversation should read exactly like the one that was left, not
/// like a provider's flattened summary of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    pub prompt: String,
    #[serde(default)]
    pub runs: Vec<AgentRun>,
}

impl Turn {
    pub fn new(prompt: String, runs: Vec<AgentRun>) -> Self {
        Self { prompt, runs }
    }

    /// The answer the user was given: the primary's. A reviewer's critique is
    /// Ducky's own second opinion, and replaying it as if the assistant had said
    /// it would corrupt the context a provider is handed.
    pub fn answer(&self) -> Option<&AgentRun> {
        self.runs.iter().find(|run| run.role == RunRole::Primary)
    }
}

/// Everything a Ducky conversation is, and everything needed to pick it back up.
///
/// The session settings live here rather than in the UI because they are part of
/// what a resumed conversation restores: coming back to a conversation you were
/// running in plan mode against a locked provider should put you back in plan
/// mode against that provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conversation {
    pub id: String,
    pub cwd: PathBuf,
    #[serde(default)]
    pub selection: SelectionMode,
    #[serde(default)]
    pub approval: ApprovalMode,
    #[serde(default = "default_true")]
    pub subagents: bool,
    /// Whether the user asked for an independent reviewer. See [`review_mode`].
    #[serde(default)]
    pub review: ReviewMode,
    #[serde(default)]
    pub turns: Vec<Turn>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_true() -> bool {
    true
}

/// How a provider is given this conversation.
///
/// A provider that already served the most recent answer still holds the whole
/// context in its own session, so it is resumed and told only what is new.
/// Anyone else is told the conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Continuation {
    /// The prompt to send.
    pub prompt: String,
    /// The provider-native session to continue, when there is one to continue.
    pub resume: Option<String>,
}

impl Continuation {
    pub fn resumes(&self) -> bool {
        self.resume.is_some()
    }
}

impl Conversation {
    pub fn new(cwd: PathBuf) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4().to_string(),
            cwd,
            selection: SelectionMode::default(),
            approval: ApprovalMode::default(),
            subagents: true,
            review: ReviewMode::default(),
            turns: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// A conversation seeded from a provider's own stored chat.
    ///
    /// The provider kept prose and nothing else, so that is what the turns hold.
    /// The native id is recorded against the runs, which is what lets the next
    /// message continue the provider's session rather than replaying to it.
    pub fn from_provider_chat(transcript: &ChatTranscript, cwd: PathBuf) -> Self {
        let provider = transcript.summary.provider;
        let mut conversation = Self::new(cwd);
        let mut pending: Option<String> = None;
        for message in &transcript.messages {
            match message.role {
                ChatRole::User => {
                    if let Some(prompt) = pending.replace(message.text.clone()) {
                        // Two user messages in a row: the first was never
                        // answered, and a turn with no answer is still a turn.
                        conversation.turns.push(Turn::new(prompt, Vec::new()));
                    }
                }
                ChatRole::Assistant => {
                    let mut run = AgentRun::restored(provider, message.text.clone());
                    run.session_id = Some(transcript.summary.native_id.clone());
                    conversation
                        .turns
                        .push(Turn::new(pending.take().unwrap_or_default(), vec![run]));
                }
            }
        }
        if let Some(prompt) = pending {
            conversation.turns.push(Turn::new(prompt, Vec::new()));
        }
        conversation.updated_at = transcript.summary.updated_at;
        conversation
    }

    /// Adds messages written in a provider native CLI after Ducky last saw its
    /// session. Existing Ducky turns retain their tool and sub-agent detail.
    pub fn append_native_messages(&mut self, transcript: &ChatTranscript) -> Vec<Turn> {
        let known = self
            .turns
            .iter()
            .flat_map(|turn| {
                let mut messages = vec![ChatMessage {
                    role: ChatRole::User,
                    text: turn.prompt.clone(),
                }];
                if let Some(answer) = turn.answer()
                    && answer.provider == transcript.summary.provider
                    && answer.session_id.as_deref() == Some(&transcript.summary.native_id)
                {
                    messages.push(ChatMessage {
                        role: ChatRole::Assistant,
                        text: answer.root.text(),
                    });
                }
                messages
            })
            .collect::<Vec<_>>();

        // The native store contains only this provider history, while Ducky can
        // have failovers. Find the latest message both views share.
        let start = transcript
            .messages
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, message)| known.contains(message).then_some(index + 1))
            .unwrap_or_default();
        let mut pending = None;
        let mut added = Vec::new();
        for message in &transcript.messages[start..] {
            match message.role {
                ChatRole::User => {
                    if let Some(prompt) = pending.replace(message.text.clone()) {
                        added.push(Turn::new(prompt, Vec::new()));
                    }
                }
                ChatRole::Assistant => {
                    let mut run =
                        AgentRun::restored(transcript.summary.provider, message.text.clone());
                    run.session_id = Some(transcript.summary.native_id.clone());
                    added.push(Turn::new(pending.take().unwrap_or_default(), vec![run]));
                }
            }
        }
        if let Some(prompt) = pending {
            added.push(Turn::new(prompt, Vec::new()));
        }
        for turn in &added {
            self.record(turn.clone());
        }
        added
    }

    /// What the conversation is about: the first thing the user asked.
    pub fn title(&self) -> &str {
        self.turns
            .first()
            .map(|turn| turn.prompt.as_str())
            .unwrap_or("(empty conversation)")
    }

    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// Whether the next turn is reviewed, reconciling the two switches that have
    /// a say.
    ///
    /// `/agents off` turns off what Ducky does *on its own*, so it suppresses the
    /// guess — but it does not overrule `/review`, which is the user asking for a
    /// reviewer in as many words. Anything else would let a general preference
    /// silently discard a specific instruction.
    pub fn review_mode(&self) -> ReviewMode {
        match self.review {
            ReviewMode::Auto if !self.subagents => ReviewMode::Never,
            mode => mode,
        }
    }

    /// The provider that gave the most recent answer. It is the only one whose
    /// native session is guaranteed to hold the whole conversation, because
    /// every earlier turn was replayed into it when it took over.
    pub fn last_provider(&self) -> Option<ProviderId> {
        self.turns
            .iter()
            .rev()
            .find_map(|turn| turn.answer().map(|run| run.provider))
    }

    /// The provider-native session that provider last used here, if it reported
    /// one. A provider that never answered, or never told Ducky its session id,
    /// has nothing to resume.
    pub fn native_session(&self, provider: ProviderId) -> Option<&str> {
        self.turns.iter().rev().find_map(|turn| {
            turn.answer()
                .filter(|run| run.provider == provider)
                .and_then(|run| run.session_id.as_deref())
        })
    }

    /// The model that provider last answered with here.
    pub fn native_model(&self, provider: ProviderId) -> Option<&ModelIdentity> {
        self.turns.iter().rev().find_map(|turn| {
            turn.answer()
                .filter(|run| run.provider == provider)
                .and_then(|run| run.root.model.as_ref())
        })
    }

    /// Every provider that has served this conversation, oldest first. This is
    /// what the session strip lists, and it is why a conversation that failed
    /// over shows two.
    pub fn providers(&self) -> Vec<ProviderId> {
        let mut providers = Vec::new();
        for turn in &self.turns {
            if let Some(run) = turn.answer()
                && !providers.contains(&run.provider)
            {
                providers.push(run.provider);
            }
        }
        providers
    }

    /// How `provider` should be given `input`.
    ///
    /// The rule is exactly one sentence: a provider is resumed only if its own
    /// session already holds every turn — which is true only of the provider that
    /// answered last. Anyone else is handed the conversation as text, so a
    /// failover loses nothing even though the new provider has never seen this
    /// conversation before.
    ///
    /// Resuming a provider that answered three turns ago would silently drop the
    /// two turns it did not serve, which is the one failure mode a conversation
    /// spanning providers must not have.
    pub fn continue_with(&self, provider: ProviderId, input: &str) -> Continuation {
        let resumable = (self.last_provider() == Some(provider))
            .then(|| self.native_session(provider))
            .flatten();
        match resumable {
            Some(session_id) => Continuation {
                prompt: input.to_owned(),
                resume: Some(session_id.to_owned()),
            },
            None => Continuation {
                prompt: self.replay(input),
                resume: None,
            },
        }
    }

    /// The conversation as text, for a provider that cannot resume it.
    ///
    /// The preamble is the same one [`crate::history`] strips back off when it
    /// reads a chat Ducky continued, so a replayed conversation is not mistaken
    /// for something the user typed.
    fn replay(&self, input: &str) -> String {
        let prior = self
            .turns
            .iter()
            .rev()
            .take(REPLAYED_TURNS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .flat_map(|turn| {
                let mut lines = Vec::new();
                if !turn.prompt.is_empty() {
                    lines.push(format!("User: {}", turn.prompt));
                }
                if let Some(answer) = turn.answer() {
                    let text = answer.root.text();
                    if !text.trim().is_empty() {
                        lines.push(format!("Assistant: {}", text.trim()));
                    }
                }
                lines
            })
            .collect::<Vec<_>>();
        if prior.is_empty() {
            return input.to_owned();
        }
        format!(
            "{TRANSCRIPT_PREAMBLE}\n\n{}\nUser: {input}",
            prior.join("\n")
        )
    }

    /// Records a finished turn.
    pub fn record(&mut self, turn: Turn) {
        self.turns.push(turn);
        self.updated_at = Utc::now();
    }

    /// Forgets everything said, keeping the settings the user chose. This is
    /// `/new`: a fresh conversation in the same directory, not a fresh Ducky.
    pub fn successor(&self) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            turns: Vec::new(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            ..self.clone()
        }
    }

    pub fn in_directory(&self, cwd: &Path) -> bool {
        self.cwd == cwd
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent::event::RunEvent,
        history::{ChatMessage, ChatSummary},
        provider::metadata::ModelIdentity,
    };

    fn answered(conversation: &mut Conversation, prompt: &str, provider: ProviderId, answer: &str) {
        let mut run = AgentRun::new(RunRole::Primary, provider, None);
        run.apply(RunEvent::Started {
            session_id: Some(format!("{provider}-session")),
            model: Some(ModelIdentity {
                id: "m".into(),
                display_name: "M".into(),
            }),
        });
        run.apply(RunEvent::Text {
            path: Default::default(),
            chunk: answer.into(),
        });
        conversation.record(Turn::new(prompt.to_owned(), vec![run]));
    }

    fn conversation() -> Conversation {
        Conversation::new(PathBuf::from("/work/app"))
    }

    /// The provider that answered last already holds the conversation, so it is
    /// resumed and told only what is new.
    #[test]
    fn the_provider_that_answered_last_is_resumed_rather_than_replayed_to() {
        let mut conversation = conversation();
        answered(
            &mut conversation,
            "fix the parser",
            ProviderId::Codex,
            "done",
        );

        let next = conversation.continue_with(ProviderId::Codex, "add a test");

        assert_eq!(next.resume.as_deref(), Some("codex-session"));
        assert_eq!(
            next.prompt, "add a test",
            "a resumed provider has the context"
        );
    }

    /// The whole point of the module: a provider taking over a conversation it
    /// has never seen is handed the conversation, so the switch loses nothing.
    #[test]
    fn a_provider_taking_over_is_given_the_whole_conversation() {
        let mut conversation = conversation();
        answered(
            &mut conversation,
            "fix the parser",
            ProviderId::Codex,
            "fixed it",
        );

        let next = conversation.continue_with(ProviderId::Claude, "add a test");

        assert!(!next.resumes(), "claude has no session here to resume");
        assert!(next.prompt.starts_with(TRANSCRIPT_PREAMBLE));
        assert!(next.prompt.contains("User: fix the parser"));
        assert!(next.prompt.contains("Assistant: fixed it"));
        assert!(next.prompt.ends_with("User: add a test"));
    }

    /// The trap this rule exists to avoid. Codex served turn one, Claude took
    /// over for turn two; Codex's own session has never heard of turn two, so
    /// coming back to Codex must replay rather than resume, or turn two vanishes.
    #[test]
    fn returning_to_an_earlier_provider_replays_instead_of_losing_the_turns_it_missed() {
        let mut conversation = conversation();
        answered(
            &mut conversation,
            "fix the parser",
            ProviderId::Codex,
            "fixed it",
        );
        answered(
            &mut conversation,
            "add a test",
            ProviderId::Claude,
            "added it",
        );

        let next = conversation.continue_with(ProviderId::Codex, "now ship it");

        assert!(
            !next.resumes(),
            "codex's session predates the claude turn and would silently drop it"
        );
        assert!(next.prompt.contains("Assistant: added it"));
        assert_eq!(
            conversation.providers(),
            [ProviderId::Codex, ProviderId::Claude]
        );
        assert_eq!(conversation.last_provider(), Some(ProviderId::Claude));
        assert_eq!(
            conversation.native_session(ProviderId::Codex),
            Some("codex-session"),
            "the session is still remembered, it is just not safe to resume"
        );
    }

    #[test]
    fn the_first_turn_is_sent_as_the_user_typed_it() {
        let conversation = conversation();
        let next = conversation.continue_with(ProviderId::Codex, "fix the parser");
        assert_eq!(next.prompt, "fix the parser");
        assert!(!next.resumes());
    }

    #[test]
    fn a_conversation_restored_from_a_provider_chat_resumes_that_provider() {
        let transcript = ChatTranscript {
            summary: ChatSummary {
                provider: ProviderId::Claude,
                native_id: "8ac2".into(),
                title: "Add pagination".into(),
                working_directory: Some(PathBuf::from("/work/app")),
                updated_at: Utc::now(),
                source: PathBuf::new(),
            },
            messages: vec![
                ChatMessage {
                    role: ChatRole::User,
                    text: "add pagination".into(),
                },
                ChatMessage {
                    role: ChatRole::Assistant,
                    text: "paginated".into(),
                },
            ],
            truncated: false,
        };

        let conversation =
            Conversation::from_provider_chat(&transcript, PathBuf::from("/work/app"));

        assert_eq!(conversation.turns.len(), 1);
        assert_eq!(conversation.title(), "add pagination");
        assert_eq!(
            conversation
                .continue_with(ProviderId::Claude, "and sort it")
                .resume
                .as_deref(),
            Some("8ac2")
        );
    }

    #[test]
    fn native_session_messages_are_appended_once() {
        let mut conversation = conversation();
        answered(
            &mut conversation,
            "first request",
            ProviderId::Codex,
            "first answer",
        );
        let transcript = ChatTranscript {
            summary: ChatSummary {
                provider: ProviderId::Codex,
                native_id: "codex-session".into(),
                title: "first request".into(),
                working_directory: Some(PathBuf::from("/work/app")),
                updated_at: Utc::now(),
                source: PathBuf::new(),
            },
            messages: vec![
                ChatMessage {
                    role: ChatRole::User,
                    text: "first request".into(),
                },
                ChatMessage {
                    role: ChatRole::Assistant,
                    text: "first answer".into(),
                },
                ChatMessage {
                    role: ChatRole::User,
                    text: "native request".into(),
                },
                ChatMessage {
                    role: ChatRole::Assistant,
                    text: "native answer".into(),
                },
            ],
            truncated: false,
        };

        let added = conversation.append_native_messages(&transcript);
        assert_eq!(added.len(), 1);
        assert_eq!(conversation.turns.len(), 2);
        assert_eq!(conversation.turns[1].prompt, "native request");
        assert_eq!(
            conversation.turns[1].answer().unwrap().root.text(),
            "native answer"
        );
        assert!(conversation.append_native_messages(&transcript).is_empty());
    }

    /// A conversation is stored and read back whole, tools and sub-agents
    /// included: a restored transcript is the one that was left, not a summary.
    #[test]
    fn a_conversation_survives_a_round_trip_through_its_stored_form() {
        let mut conversation = conversation();
        conversation.approval = ApprovalMode::Plan;
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
        run.apply(RunEvent::ToolStarted {
            path: Default::default(),
            call: "call_1".into(),
            name: "Read".into(),
            summary: "src/main.rs".into(),
        });
        run.apply(RunEvent::Text {
            path: Default::default(),
            chunk: "here you go".into(),
        });
        conversation.record(Turn::new("read main".into(), vec![run]));

        let stored = serde_json::to_string(&conversation).unwrap();
        let restored: Conversation = serde_json::from_str(&stored).unwrap();

        assert_eq!(restored.id, conversation.id);
        assert_eq!(restored.approval, ApprovalMode::Plan);
        assert_eq!(restored.turns.len(), 1);
        let run = restored.turns[0].answer().unwrap();
        assert_eq!(run.root.text(), "here you go");
        assert_eq!(
            run.root.nodes.len(),
            2,
            "the tool call is part of the turn, not decoration on it"
        );
    }
}
