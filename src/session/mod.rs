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
    provider::approval::ApprovalMode,
    provider::catalog::SelectionMode,
    provider::metadata::ModelIdentity,
    provider::{ImageAttachment, ProviderId},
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
    pub images: Vec<ImageAttachment>,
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
            images: Vec::new(),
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
            images: Vec::new(),
            runs,
            at: at.or_else(|| Some(Utc::now())),
            changes: None,
            reverted: false,
        }
    }

    /// The answer the user was given: the last primary attempt's, after any
    /// failover or approval-mode restart. A reviewer's critique is
    /// Ducky's own second opinion, and replaying it as if the assistant had said
    /// it would corrupt the context a provider is handed.
    pub fn answer(&self) -> Option<&AgentRun> {
        self.runs
            .iter()
            .rev()
            .find(|run| run.role == RunRole::Primary)
    }
}

/// Provider stores split prose into different blocks than the live stream.
fn compact_prose(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}

/// The exact native chat a provider-store restore must continue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeOrigin {
    pub provider: ProviderId,
    pub session_id: String,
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
    /// The isolated checkout created for this conversation.
    #[serde(default)]
    pub worktree: Option<crate::worktree::SessionWorktree>,
    #[serde(default)]
    pub selection: SelectionMode,
    /// A provider-store restore must keep continuing that native conversation.
    /// Ordinary Ducky conversations remain free to move between providers.
    #[serde(default)]
    pub native_origin: Option<NativeOrigin>,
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
    pub images: Vec<ImageAttachment>,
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
            worktree: None,
            selection: SelectionMode::default(),
            native_origin: None,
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
        let provider = transcript.summary.provider;
        let mut conversation = Self::new(cwd);
        conversation.native_origin = Some(NativeOrigin {
            provider,
            session_id: transcript.summary.native_id.clone(),
        });
        conversation.selection = SelectionMode::Provider {
            provider,
            tier: Default::default(),
        };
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

    /// A provider may migrate a legacy chat into a new native session while
    /// retaining its history. Only a verified migration should call this: a
    /// different id on its own is not proof that two chats are the same one.
    pub fn reassociate_native_session(
        &mut self,
        provider: ProviderId,
        from: &str,
        to: &str,
    ) -> bool {
        if from == to || from.is_empty() || to.is_empty() {
            return false;
        }
        let mut changed = false;
        if let Some(origin) = &mut self.native_origin
            && origin.provider == provider
            && origin.session_id == from
        {
            origin.session_id = to.to_owned();
            changed = true;
        }
        for run in self.turns.iter_mut().flat_map(|turn| &mut turn.runs) {
            if run.provider == provider && run.session_id.as_deref() == Some(from) {
                run.session_id = Some(to.to_owned());
                changed = true;
            }
        }
        if changed {
            self.updated_at = Utc::now();
        }
        changed
    }

    /// Native restoration keeps a compatible model/provider choice. Auto is
    /// pinned to the native owner, because another provider cannot resume it.
    pub fn selection_for_provider_restore(
        &self,
        provider: ProviderId,
    ) -> Result<SelectionMode, String> {
        match &self.selection {
            SelectionMode::Auto { tier } => Ok(SelectionMode::Provider {
                provider,
                tier: *tier,
            }),
            selection if selection.provider() == Some(provider) => Ok(selection.clone()),
            selection => Err(format!(
                "This chat belongs to {provider}, but {} is locked. Run /use auto before restoring it, or restore a chat from the locked provider.",
                selection.provider().map_or_else(
                    || "another provider".into(),
                    |provider| provider.to_string()
                )
            )),
        }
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
            .filter(|message| !message.text.is_empty())
            .collect::<Vec<_>>();

        // A truncated native tail may begin halfway through a known turn.
        // Require a complete ordered suffix, so an earlier repeated reply cannot
        // advance the boundary past a genuinely new exchange. Keep the earliest
        // complete match and the raw indices of split commentary/final messages.
        let known = known
            .iter()
            .map(|message| (message.role, compact_prose(&message.text)))
            .collect::<Vec<_>>();
        let native = transcript
            .messages
            .iter()
            .map(|message| (message.role, compact_prose(&message.text)))
            .collect::<Vec<_>>();
        let start = (1..=known.len().min(native.len()))
            .rev()
            .find_map(|length| {
                let mut start = 0;
                for (role, text) in &known[known.len() - length..] {
                    let mut assistant_span = String::new();
                    let index = native.iter().enumerate().skip(start).find_map(
                        |(index, (native_role, native_text))| {
                            match native_role {
                                ChatRole::User => assistant_span.clear(),
                                ChatRole::Assistant => assistant_span.push_str(native_text),
                            }
                            (*native_role == *role
                                && (native_text == text
                                    || (*role == ChatRole::Assistant && assistant_span == *text)))
                                .then_some(index)
                        },
                    )?;
                    start = index + 1;
                }
                Some(start)
            })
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
    /// one, or the exact binding supplied by a provider-store restore. This
    /// also lets a stored native chat resume before its first assistant answer.
    pub fn native_session(&self, provider: ProviderId) -> Option<&str> {
        if let Some(id) = self
            .latest_answer(provider)
            .and_then(|run| run.session_id.as_deref())
        {
            return Some(id);
        }
        // A restored chat has an explicit binding, even before its first answer
        // or when its resumed response omits the ID. A newer reported identity
        // invalidates that fallback; returning the old origin would lose context.
        let origin = self
            .native_origin
            .as_ref()
            .filter(|origin| origin.provider == provider)?;
        let reported = self
            .turns
            .iter()
            .rev()
            .filter_map(Turn::answer)
            .filter(|run| run.provider == provider)
            .find_map(|run| run.session_id.as_deref());
        reported
            .is_none_or(|id| id == origin.session_id)
            .then_some(origin.session_id.as_str())
    }

    /// The model the provider's most recent answer reported, if any.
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
        let mut providers = self
            .native_origin
            .as_ref()
            .map(|origin| vec![origin.provider])
            .unwrap_or_default();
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
        let resumable = (self.last_provider() == Some(provider)
            || self
                .native_origin
                .as_ref()
                .is_some_and(|origin| origin.provider == provider))
        .then(|| self.native_session(provider))
        .flatten();
        match resumable {
            Some(session_id) => Continuation {
                images: Vec::new(),
                prompt: input.to_owned(),
                resume: Some(session_id.to_owned()),
            },
            None => Continuation {
                images: self
                    .turns
                    .iter()
                    .rev()
                    .take(REPLAYED_TURNS)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .flat_map(|turn| turn.images.iter().cloned())
                    .collect(),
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
        let mut image_index = 1;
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
                if !turn.images.is_empty() {
                    let end = image_index + turn.images.len() - 1;
                    lines.push(format!("Images attached to this user message: image blocks {image_index} through {end}, in order."));
                    image_index = end + 1;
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
            cwd: self
                .worktree
                .as_ref()
                .map_or_else(|| self.cwd.clone(), |tree| tree.original_directory.clone()),
            worktree: None,
            native_origin: None,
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
            cwd: self
                .worktree
                .as_ref()
                .map_or_else(|| self.cwd.clone(), |tree| tree.original_directory.clone()),
            worktree: None,
            native_origin: None,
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

    /// The directory whose trust answer governs this conversation.
    ///
    /// A session worktree is Ducky's own checkout of the directory the user
    /// opened, made at their request from the repository they were asked about.
    /// The answer they gave there covers it: asking again about a path Ducky
    /// itself just created — and again for every `/new` — would be asking the
    /// same question with a different number on the end. Anything that is not
    /// a session worktree is answered for on its own account.
    pub fn trust_root(&self) -> &Path {
        match &self.worktree {
            Some(tree) if tree.path == self.cwd => &tree.original_directory,
            _ => &self.cwd,
        }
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

    #[test]
    fn image_attachments_survive_persistence_and_provider_handover() {
        let mut conversation = conversation();
        answered(
            &mut conversation,
            "describe [image 1]",
            ProviderId::Claude,
            "one",
        );
        let image = ImageAttachment {
            path: "/fixture/image.png".into(),
            media_type: "image/png".into(),
        };
        conversation.turns[0].images.push(image.clone());
        let loaded: Conversation =
            serde_json::from_str(&serde_json::to_string(&conversation).unwrap()).unwrap();
        assert!(
            loaded
                .continue_with(ProviderId::Claude, "continue")
                .images
                .is_empty(),
            "resuming already holds prior images"
        );
        assert_eq!(
            loaded.continue_with(ProviderId::Codex, "continue").images,
            vec![image]
        );
        let old: Turn = serde_json::from_value(serde_json::json!({"prompt":"legacy"})).unwrap();
        assert!(old.images.is_empty());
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

        assert_eq!(
            conversation.native_origin.as_ref().unwrap().provider,
            ProviderId::Claude
        );
        let persisted: Conversation =
            serde_json::from_value(serde_json::to_value(&conversation).unwrap()).unwrap();
        assert_eq!(persisted.native_origin, conversation.native_origin);
        // A provider can persist a new or unanswered chat before any assistant
        // run exists. The native binding must survive independently of runs.
        for messages in [Vec::new(), vec![transcript.messages[0].clone()]] {
            let mut unanswered = transcript.clone();
            unanswered.messages = messages;
            let restored =
                Conversation::from_provider_chat(&unanswered, PathBuf::from("/work/app"));
            let temp = tempfile::tempdir().unwrap();
            let store = crate::store::Store::open_at(temp.path().join("test.db")).unwrap();
            store.save_conversation(&restored).unwrap();
            let mut loaded = store.load_conversation(&restored.id).unwrap();
            assert_eq!(loaded.providers(), vec![ProviderId::Claude]);
            assert!(loaded.native_model(ProviderId::Claude).is_none());
            let continuation = loaded.continue_with(ProviderId::Claude, "continue exactly here");
            assert_eq!(continuation.resume.as_deref(), Some("8ac2"));
            assert_eq!(continuation.prompt, "continue exactly here");
            assert!(loaded.reassociate_native_session(ProviderId::Claude, "8ac2", "migrated"));
            assert_eq!(loaded.native_session(ProviderId::Claude), Some("migrated"));
            assert_eq!(
                loaded
                    .continue_with(ProviderId::Claude, "next")
                    .resume
                    .as_deref(),
                Some("migrated")
            );
            assert!(loaded.fork(1).native_origin.is_none());
            assert!(loaded.successor().native_origin.is_none());
        }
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
    fn a_verified_native_migration_reassociates_only_the_matching_provider_session() {
        let mut conversation = conversation();
        answered(
            &mut conversation,
            "first",
            ProviderId::Codex,
            "codex answer",
        );
        answered(
            &mut conversation,
            "second",
            ProviderId::Claude,
            "claude answer",
        );
        assert!(conversation.reassociate_native_session(
            ProviderId::Codex,
            "codex-session",
            "migrated-id"
        ));
        assert_eq!(
            conversation.native_session(ProviderId::Codex),
            Some("migrated-id")
        );
        assert_eq!(
            conversation.native_session(ProviderId::Claude),
            Some("claude-session")
        );
        assert_eq!(
            conversation.turns[0].answer().unwrap().root.text(),
            "codex answer"
        );
        assert!(!conversation.reassociate_native_session(
            ProviderId::Codex,
            "codex-session",
            "migrated-id"
        ));
        assert!(!conversation.reassociate_native_session(ProviderId::Codex, "migrated-id", ""));
    }

    #[test]
    fn native_sync_keeps_new_turns_that_repeat_a_known_prompt_and_answer() {
        let mut conversation = conversation();
        answered(
            &mut conversation,
            "repeat the marker",
            ProviderId::Codex,
            "MARKER",
        );
        let transcript = ChatTranscript {
            summary: ChatSummary {
                provider: ProviderId::Codex,
                native_id: "codex-session".into(),
                title: "repeat the marker".into(),
                working_directory: None,
                updated_at: Utc::now(),
                source: PathBuf::new(),
            },
            messages: [
                (ChatRole::User, "repeat the marker"),
                (ChatRole::Assistant, "MARKER"),
                (ChatRole::User, "repeat the marker"),
                (ChatRole::Assistant, "MARKER"),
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
            "a new native exchange with repeated prose disappeared"
        );
        assert_eq!(added[0].prompt, "repeat the marker");
        assert_eq!(added[0].answer().unwrap().root.text(), "MARKER");
        assert!(
            conversation.append_native_messages(&transcript).is_empty(),
            "the same exchange was imported twice"
        );
    }

    #[test]
    fn native_sync_matches_a_streamed_answer_split_across_messages_after_a_restart() {
        let mut conversation = conversation();
        answered(
            &mut conversation,
            "original task",
            ProviderId::Codex,
            "Checking the work.\n\nDone.",
        );
        let transcript = ChatTranscript {
            summary: ChatSummary {
                provider: ProviderId::Codex,
                native_id: "codex-session".into(),
                title: "original task".into(),
                working_directory: None,
                updated_at: Utc::now(),
                source: PathBuf::new(),
            },
            messages: vec![
                ChatMessage {
                    role: ChatRole::User,
                    text: "original task".into(),
                },
                ChatMessage {
                    role: ChatRole::User,
                    text: "internal mode restart continuation".into(),
                },
                ChatMessage {
                    role: ChatRole::Assistant,
                    text: "Checking the work.".into(),
                },
                ChatMessage {
                    role: ChatRole::Assistant,
                    text: "Done.".into(),
                },
                ChatMessage {
                    role: ChatRole::User,
                    text: "actual native question".into(),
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
        assert_eq!(added[0].prompt, "actual native question");
        assert_eq!(added[0].answer().unwrap().root.text(), "native answer");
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
    #[test]
    fn native_restore_pins_auto_and_refuses_conflicting_explicit_selections() {
        use crate::provider::catalog::ModelTier;
        let mut conversation = conversation();
        conversation.selection = SelectionMode::Auto {
            tier: ModelTier::Fast,
        };
        assert_eq!(
            conversation
                .selection_for_provider_restore(ProviderId::Mistral)
                .unwrap(),
            SelectionMode::Provider {
                provider: ProviderId::Mistral,
                tier: ModelTier::Fast
            }
        );
        conversation.selection = SelectionMode::Model {
            provider: ProviderId::Mistral,
            model_id: "user-model".into(),
        };
        assert_eq!(
            conversation
                .selection_for_provider_restore(ProviderId::Mistral)
                .unwrap(),
            conversation.selection
        );
        assert!(
            conversation
                .selection_for_provider_restore(ProviderId::Claude)
                .unwrap_err()
                .contains("/use auto")
        );
        conversation.selection = SelectionMode::Provider {
            provider: ProviderId::Claude,
            tier: ModelTier::Balanced,
        };
        assert!(
            conversation
                .selection_for_provider_restore(ProviderId::Mistral)
                .is_err()
        );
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
    #[test]
    fn a_native_origin_survives_an_idless_resumed_answer() {
        let mut conversation = conversation();
        conversation.native_origin = Some(NativeOrigin {
            provider: ProviderId::Codex,
            session_id: "codex-session".into(),
        });
        assert_eq!(
            conversation.native_session(ProviderId::Codex),
            Some("codex-session")
        );
        answered(&mut conversation, "first", ProviderId::Codex, "answer");
        conversation.record(Turn::new(
            "second".into(),
            vec![AgentRun::restored(
                ProviderId::Codex,
                "idless answer".into(),
            )],
        ));
        assert_eq!(
            conversation
                .continue_with(ProviderId::Codex, "third")
                .resume
                .as_deref(),
            Some("codex-session")
        );
        assert!(conversation.native_model(ProviderId::Codex).is_none());
    }

    #[test]
    fn an_idless_answer_never_resurrects_an_origin_before_a_newer_reported_session() {
        let mut conversation = conversation();
        conversation.native_origin = Some(NativeOrigin {
            provider: ProviderId::Codex,
            session_id: "old-origin".into(),
        });
        answered(
            &mut conversation,
            "new session",
            ProviderId::Codex,
            "answer",
        );
        conversation.record(Turn::new(
            "second".into(),
            vec![AgentRun::restored(
                ProviderId::Codex,
                "idless answer".into(),
            )],
        ));
        assert!(conversation.native_session(ProviderId::Codex).is_none());
    }
}
