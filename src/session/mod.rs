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
    rewind::Changes,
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
    /// When the prompt was sent.
    ///
    /// `None` says Ducky does not know, and that is a real answer rather than a
    /// gap to be filled. A turn reconstructed from a *provider's* store was had
    /// at a time nobody recorded, and a turn written down before this field
    /// existed has none either — `#[serde(default)]` is what lets those come
    /// back as the unknown they are. Stamping either with the moment it was read
    /// would put a lie in the conversation.
    #[serde(default)]
    pub at: Option<DateTime<Utc>>,
    /// What this turn did to the files, **as git saw it** — not as the provider
    /// reported it. `None` where there is no git to see with, or where the turn
    /// changed nothing. See [`crate::rewind`] for why the provider's own account
    /// of its edits is not usable here.
    #[serde(default)]
    pub changes: Option<Changes>,
    /// Whether this turn's changes are currently taken back.
    ///
    /// Kept with the turn rather than in the interface: a conversation restored
    /// tomorrow should still know which of its turns are standing.
    #[serde(default)]
    pub reverted: bool,
}

impl Turn {
    /// A turn whose time is not known: one being reconstructed from somebody
    /// else's record of it.
    pub fn new(prompt: String, runs: Vec<AgentRun>) -> Self {
        Self {
            prompt,
            runs,
            at: None,
            changes: None,
            reverted: false,
        }
    }

    /// A turn that happened here, at a time Ducky watched.
    pub fn sent(prompt: String, runs: Vec<AgentRun>, at: Option<DateTime<Utc>>) -> Self {
        Self {
            prompt,
            runs,
            at: at.or_else(|| Some(Utc::now())),
            changes: None,
            reverted: false,
        }
    }

    /// The answer the user was given: the last primary's, after any failover.
    /// Earlier attempts remain visible but are not replayed as the answer.
    /// A reviewer's critique is
    /// Ducky's own second opinion, and replaying it as if the assistant had said
    /// it would corrupt the context a provider is handed.
    pub fn answer(&self) -> Option<&AgentRun> {
        self.runs
            .iter()
            .rev()
            .find(|run| run.role == RunRole::Primary)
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
    /// A name the user gave this conversation.
    ///
    /// `None` means the title is the first prompt, which is right nearly always:
    /// what you asked first is what the conversation is about. This is for the
    /// one that turned into something else, and for the one you want to
    /// recognise tomorrow. `#[serde(default)]` so every conversation written
    /// down before this existed comes back unnamed rather than not at all.
    #[serde(default)]
    pub name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

fn default_true() -> bool {
    true
}

/// A title short enough to have something appended to it. A conversation's title
/// is its first prompt, which can be a paragraph.
fn compact(title: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    match title.char_indices().nth(40) {
        None => title,
        Some((cut, _)) => format!("{}…", &title[..cut]),
    }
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
            name: None,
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
        let cwd = transcript.summary.working_directory.clone().unwrap_or(cwd);
        let mut conversation = Self::new(cwd);
        conversation.turns = native_turns(&transcript.summary, &transcript.messages);
        conversation.updated_at = transcript.summary.updated_at;
        conversation
    }

    /// Adds messages written in a provider native CLI after Ducky last saw its
    /// session. Existing Ducky turns retain their tool and sub-agent detail.
    pub fn append_native_messages(&mut self, transcript: &ChatTranscript) -> Vec<Turn> {
        let known = self
            .turns
            .iter()
            .filter_map(|turn| {
                turn.answer()
                    .filter(|answer| {
                        answer.provider == transcript.summary.provider
                            && answer.session_id.as_deref() == Some(&transcript.summary.native_id)
                    })
                    .map(|answer| (turn, answer))
            })
            .flat_map(|(turn, answer)| {
                [
                    ChatMessage {
                        role: ChatRole::User,
                        text: turn.prompt.clone(),
                    },
                    ChatMessage {
                        role: ChatRole::Assistant,
                        text: answer.root.text(),
                    },
                ]
            })
            .collect::<Vec<_>>();

        // Match the longest ordered suffix of this session's known history,
        // taking its first occurrence. A later "Done" is not evidence that its
        // entire turn has already been imported. Suffixes also allow the native
        // reader to return only a truncated tail of the history.
        let start = (1..=known.len().min(transcript.messages.len()))
            .rev()
            .find_map(|length| {
                let suffix = &known[known.len() - length..];
                transcript
                    .messages
                    .windows(length)
                    .position(|window| window == suffix)
                    .map(|index| index + length)
            })
            .unwrap_or_default();
        let added = native_turns(&transcript.summary, &transcript.messages[start..]);
        for turn in &added {
            self.record(turn.clone());
        }
        added
    }

    /// What the conversation is about: the first thing the user asked.
    /// What this conversation is called: the name the user gave it, or failing
    /// that the first thing they asked.
    pub fn title(&self) -> &str {
        if let Some(name) = self.name.as_deref().filter(|name| !name.trim().is_empty()) {
            return name;
        }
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
        self.latest_answer(provider)
            .and_then(|run| run.session_id.as_deref())
    }

    /// The model that provider last answered with here.
    pub fn native_model(&self, provider: ProviderId) -> Option<&ModelIdentity> {
        self.latest_answer(provider)
            .and_then(|run| run.root.model.as_ref())
    }

    fn latest_answer(&self, provider: ProviderId) -> Option<&AgentRun> {
        self.turns
            .iter()
            .rev()
            .filter_map(Turn::answer)
            .find(|run| run.provider == provider)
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
    /// A conversation that keeps the first `turns` of this one and starts a life
    /// of its own. The original is untouched.
    ///
    /// **Every provider session id is dropped, and that is the whole of what
    /// makes this a fork.** The provider's own session still holds this
    /// conversation *including the turns being left behind* — so resuming it
    /// would hand the new conversation exactly the context it was forked to
    /// escape, and the fork would be a lie the user could not see.
    ///
    /// Without a session to resume, [`continue_with`](Self::continue_with)
    /// replays the kept turns as text. That is not a workaround: it is what this
    /// module was built to do for a provider that never served a conversation,
    /// and a fork is precisely that — a conversation nobody has served yet.
    ///
    /// It follows that a fork needs nothing from the provider CLIs, and works
    /// the same on all of them.
    pub fn fork(&self, turns: usize) -> Self {
        let mut kept = self.turns.iter().take(turns).cloned().collect::<Vec<_>>();
        for turn in &mut kept {
            for run in &mut turn.runs {
                run.session_id = None;
            }
        }
        Self {
            id: Uuid::new_v4().to_string(),
            turns: kept,
            // Both would otherwise derive the same title from the same first
            // prompt, and `/resume` would list two conversations with one name.
            name: Some(format!("{} · fork", compact(self.title()))),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            ..self.clone()
        }
    }

    pub fn successor(&self) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            turns: Vec::new(),
            // A name describes the conversation that had it, not the settings
            // it was had under — and `..self.clone()` would carry it to a
            // conversation it says nothing true about.
            name: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            ..self.clone()
        }
    }

    pub fn in_directory(&self, cwd: &Path) -> bool {
        self.cwd == cwd
    }
}

/// Rebuild provider prose into turns in one place, for both restore and sync.
/// Consecutive user messages and a trailing unanswered prompt remain turns.
fn native_turns(summary: &crate::history::ChatSummary, messages: &[ChatMessage]) -> Vec<Turn> {
    let mut turns = Vec::new();
    let mut pending = None;
    for message in messages {
        match message.role {
            ChatRole::User => {
                if let Some(prompt) = pending.replace(message.text.clone()) {
                    turns.push(Turn::new(prompt, Vec::new()));
                }
            }
            ChatRole::Assistant => {
                let mut run = AgentRun::restored(summary.provider, message.text.clone());
                run.session_id = Some(summary.native_id.clone());
                turns.push(Turn::new(pending.take().unwrap_or_default(), vec![run]));
            }
        }
    }
    if let Some(prompt) = pending {
        turns.push(Turn::new(prompt, Vec::new()));
    }
    turns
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

    #[test]
    fn a_failover_records_the_provider_that_actually_answered() {
        let mut conversation = conversation();
        let mut exhausted = AgentRun::restored(ProviderId::Codex, "partial work".into());
        exhausted.session_id = Some("old-thread".into());
        exhausted.apply(RunEvent::Finished {
            success: false,
            exit_code: Some(1),
        });
        let mut answer = AgentRun::restored(ProviderId::Claude, "finished work".into());
        answer.session_id = Some("new-session".into());
        let mut reviewer = AgentRun::restored(ProviderId::Codex, "review only".into());
        reviewer.role = RunRole::Reviewer;
        conversation.record(Turn::new(
            "finish it".into(),
            vec![exhausted, answer, reviewer],
        ));

        assert_eq!(
            conversation.turns[0].answer().unwrap().root.text(),
            "finished work"
        );
        assert_eq!(conversation.last_provider(), Some(ProviderId::Claude));
        assert_eq!(
            conversation
                .continue_with(ProviderId::Claude, "next")
                .resume
                .as_deref(),
            Some("new-session")
        );
        let replay = conversation.continue_with(ProviderId::Codex, "next");
        assert!(replay.resume.is_none());
        assert!(replay.prompt.contains("finished work"));
        assert!(!replay.prompt.contains("partial work"));
        assert!(!replay.prompt.contains("review only"));
    }

    #[test]
    fn a_turn_without_a_session_id_never_resumes_an_older_session() {
        let mut conversation = conversation();
        answered(
            &mut conversation,
            "first",
            ProviderId::Claude,
            "first answer",
        );
        conversation.record(Turn::new(
            "second".into(),
            vec![AgentRun::restored(
                ProviderId::Claude,
                "second answer".into(),
            )],
        ));
        assert_eq!(conversation.native_session(ProviderId::Claude), None);
        assert_eq!(conversation.native_model(ProviderId::Claude), None);
        let next = conversation.continue_with(ProviderId::Claude, "third");
        assert!(next.resume.is_none());
        assert!(next.prompt.contains("first answer"));
        assert!(next.prompt.contains("second answer"));
    }

    #[test]
    fn native_restore_and_sync_preserve_incomplete_turns_and_recorded_directories() {
        let mut transcript = ChatTranscript {
            summary: ChatSummary {
                provider: ProviderId::Codex,
                native_id: "native-session".into(),
                title: "chat".into(),
                working_directory: Some(PathBuf::from("/recorded")),
                updated_at: Utc::now(),
                source: PathBuf::new(),
            },
            messages: [
                (ChatRole::Assistant, "intro"),
                (ChatRole::User, "unanswered"),
                (ChatRole::User, "answered"),
                (ChatRole::Assistant, "reply"),
                (ChatRole::User, "pending"),
            ]
            .into_iter()
            .map(|(role, text)| ChatMessage {
                role,
                text: text.into(),
            })
            .collect(),
            truncated: true,
        };
        let restored = Conversation::from_provider_chat(&transcript, PathBuf::from("/fallback"));
        assert_eq!(restored.cwd, PathBuf::from("/recorded"));
        let mut synced = conversation();
        synced.append_native_messages(&transcript);
        for turns in [&restored.turns, &synced.turns] {
            let messages = turns
                .iter()
                .map(|turn| {
                    (
                        turn.prompt.as_str(),
                        turn.answer().map(|run| run.root.text()),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                messages,
                [
                    ("", Some("intro".into())),
                    ("unanswered", None),
                    ("answered", Some("reply".into())),
                    ("pending", None)
                ]
            );
            assert!(turns.iter().all(|turn| turn.at.is_none()));
        }
        transcript.summary.working_directory = None;
        assert_eq!(
            Conversation::from_provider_chat(&transcript, PathBuf::from("/fallback")).cwd,
            PathBuf::from("/fallback")
        );
    }

    /// The title is the first prompt until somebody says otherwise, and the
    /// point of saying otherwise is the conversation that turned into something
    /// its first prompt no longer describes.
    #[test]
    fn a_conversation_is_called_what_it_was_asked_until_it_is_named() {
        let mut conversation = conversation();
        assert_eq!(conversation.title(), "(empty conversation)");

        conversation.record(Turn::new("fix the parser".into(), Vec::new()));
        assert_eq!(conversation.title(), "fix the parser");

        conversation.name = Some("the parser rewrite".into());
        assert_eq!(conversation.title(), "the parser rewrite");

        conversation.name = Some("   ".into());
        assert_eq!(
            conversation.title(),
            "fix the parser",
            "a name of nothing is not a name"
        );
    }

    /// `/new` keeps the settings and drops everything the old conversation was
    /// about. A name is the latter — carrying it over would put a title on a
    /// conversation it says nothing true about.
    #[test]
    fn a_new_conversation_does_not_inherit_the_old_ones_name() {
        let mut conversation = conversation();
        conversation.record(Turn::new("fix the parser".into(), Vec::new()));
        conversation.name = Some("the parser rewrite".into());
        conversation.approval = ApprovalMode::Plan;

        let next = conversation.successor();
        assert_eq!(next.name, None);
        assert_eq!(next.title(), "(empty conversation)");
        assert_eq!(
            next.approval,
            ApprovalMode::Plan,
            "the settings it was had under do carry"
        );
    }

    /// Every conversation written down before `name` existed has to come back
    /// unnamed rather than not at all.
    #[test]
    fn a_conversation_stored_before_names_existed_comes_back_unnamed() {
        let stored = r#"{"id":"c1","cwd":"/work","created_at":"2024-03-09T14:32:00Z",
                         "updated_at":"2024-03-09T14:32:00Z"}"#;
        let conversation: Conversation = serde_json::from_str(stored).unwrap();
        assert_eq!(conversation.name, None);
        assert_eq!(conversation.title(), "(empty conversation)");
    }

    /// Every conversation written down before `at` existed has to come back, and
    /// come back saying it does not know when it happened — rather than failing
    /// to parse, or defaulting to an epoch that would print as 1970.
    #[test]
    fn a_turn_stored_before_ducky_recorded_the_time_comes_back_without_one() {
        let stored = r#"{"prompt":"fix the parser","runs":[]}"#;
        let turn: Turn = serde_json::from_str(stored).unwrap();
        assert_eq!(turn.prompt, "fix the parser");
        assert_eq!(turn.at, None, "it does not know, and says so");
    }

    #[test]
    fn a_turn_had_here_records_when_and_survives_the_round_trip() {
        let turn = Turn::sent("fix the parser".into(), Vec::new(), None);
        let at = turn.at.expect("a turn had here knows when it was had");

        let back: Turn = serde_json::from_str(&serde_json::to_string(&turn).unwrap()).unwrap();
        assert_eq!(back.at, Some(at));
    }

    /// A turn being rebuilt from a provider's own store was had at a time nobody
    /// wrote down, and `Turn::new` is the constructor those paths use.
    #[test]
    fn a_turn_reconstructed_from_elsewhere_claims_no_time() {
        assert_eq!(Turn::new("fix the parser".into(), Vec::new()).at, None);
    }

    /// A fork keeps what came before and drops the rest, and the original is
    /// untouched.
    #[test]
    fn a_fork_keeps_the_turns_before_it_and_leaves_the_original_alone() {
        let mut conversation = conversation();
        answered(&mut conversation, "first", ProviderId::Codex, "one");
        answered(&mut conversation, "second", ProviderId::Codex, "two");
        answered(&mut conversation, "third", ProviderId::Codex, "three");

        let forked = conversation.fork(1);
        assert_eq!(
            forked
                .turns
                .iter()
                .map(|t| t.prompt.as_str())
                .collect::<Vec<_>>(),
            ["first"]
        );
        assert_ne!(forked.id, conversation.id);
        assert_eq!(conversation.turns.len(), 3, "the original is untouched");
    }

    /// **The whole of what makes a fork a fork.** The provider's own session
    /// still holds this conversation *including the turns being dropped*, so a
    /// fork that kept the session id would resume it and be handed back exactly
    /// the context it was forked to escape — silently, and with no way to see it.
    #[test]
    fn a_fork_cannot_resume_the_session_it_forked_away_from() {
        let mut conversation = conversation();
        answered(&mut conversation, "first", ProviderId::Codex, "one");
        answered(
            &mut conversation,
            "the one that went wrong",
            ProviderId::Codex,
            "two",
        );
        assert_eq!(
            conversation.native_session(ProviderId::Codex),
            Some("codex-session"),
            "the original resumes, as it should"
        );

        let forked = conversation.fork(1);
        assert_eq!(
            forked.native_session(ProviderId::Codex),
            None,
            "the fork has no session to resume"
        );

        let next = forked.continue_with(ProviderId::Codex, "try it differently");
        assert_eq!(next.resume, None, "so it is replayed rather than resumed");
        assert!(
            next.prompt.contains("first") && !next.prompt.contains("went wrong"),
            "and what is replayed is the kept turns only: {}",
            next.prompt
        );
    }

    #[test]
    fn a_fork_is_named_so_the_two_are_told_apart() {
        let mut conversation = conversation();
        answered(
            &mut conversation,
            "fix the parser",
            ProviderId::Codex,
            "done",
        );

        let forked = conversation.fork(1);
        assert_eq!(forked.title(), "fix the parser · fork");
        assert_ne!(forked.title(), conversation.title());
    }

    /// Forking at nothing is a conversation with nothing in it, which is what
    /// rewinding past your first prompt asks for.
    #[test]
    fn a_fork_at_the_first_turn_keeps_nothing() {
        let mut conversation = conversation();
        answered(&mut conversation, "first", ProviderId::Codex, "one");
        assert!(conversation.fork(0).turns.is_empty());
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

    #[test]
    fn native_sync_keeps_repeated_answers_and_even_identical_turns() {
        for next_prompt in ["second request", "first request"] {
            let mut conversation = conversation();
            answered(
                &mut conversation,
                "first request",
                ProviderId::Codex,
                "Done",
            );
            let transcript = ChatTranscript {
                summary: ChatSummary {
                    provider: ProviderId::Codex,
                    native_id: "codex-session".into(),
                    title: "first request".into(),
                    working_directory: None,
                    updated_at: Utc::now(),
                    source: PathBuf::new(),
                },
                messages: [
                    (ChatRole::User, "first request"),
                    (ChatRole::Assistant, "Done"),
                    (ChatRole::User, next_prompt),
                    (ChatRole::Assistant, "Done"),
                ]
                .into_iter()
                .map(|(role, text)| ChatMessage {
                    role,
                    text: text.into(),
                })
                .collect(),
                truncated: false,
            };
            let added = conversation.append_native_messages(&transcript);
            assert_eq!(
                added.len(),
                1,
                "repeated text must not swallow an unseen turn"
            );
            assert_eq!(added[0].prompt, next_prompt);
            assert_eq!(added[0].answer().unwrap().root.text(), "Done");
            assert!(conversation.append_native_messages(&transcript).is_empty());
        }
    }

    #[test]
    fn native_sync_matches_a_truncated_history_before_a_repeated_reply() {
        let mut conversation = conversation();
        answered(&mut conversation, "first", ProviderId::Codex, "Done");
        answered(&mut conversation, "second", ProviderId::Codex, "Done");
        let transcript = ChatTranscript {
            summary: ChatSummary {
                provider: ProviderId::Codex,
                native_id: "codex-session".into(),
                title: "first".into(),
                working_directory: None,
                updated_at: Utc::now(),
                source: PathBuf::new(),
            },
            messages: [
                (ChatRole::Assistant, "Done"),
                (ChatRole::User, "third"),
                (ChatRole::Assistant, "Done"),
            ]
            .into_iter()
            .map(|(role, text)| ChatMessage {
                role,
                text: text.into(),
            })
            .collect(),
            truncated: true,
        };
        let added = conversation.append_native_messages(&transcript);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].prompt, "third");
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
