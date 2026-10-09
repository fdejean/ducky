//! What Ducky knows about a run in progress, and what the transcript draws.
//!
//! A run is a tree because a sub-agent is a tree: an agent owns prose, tool
//! calls, and other agents, in the order they happened. Folding [`RunEvent`]s
//! into this structure is the whole of Ducky's understanding of a provider run —
//! the TUI only ever renders it, and never parses a provider's output itself.
//!
//! Ducky's own reviewer is not special here. It is a second [`AgentRun`] beside
//! the primary's, so it renders through the same code as a provider's native
//! sub-agent and appears in the same roster.
//!
//! The whole tree is serializable, because a run outlives the process that
//! watched it: [`crate::session`] stores it and restores it. That is why an
//! agent is clocked in wall time rather than with an `Instant` — a monotonic
//! clock cannot be written down, and a run read back from yesterday still has to
//! be able to say how long it took.

use crate::{
    agent::event::FileEdit,
    agent::{
        event::{AgentPath, RunEvent, ToolOutcome},
        interaction::{InteractionId, InteractionRequest},
    },
    provider::ProviderId,
    provider::metadata::ModelIdentity,
    usage::UsageSample,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Why Ducky started this agent. Providers do not know about this distinction;
/// it is Ducky's own orchestration showing through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunRole {
    Primary,
    Reviewer,
}

impl RunRole {
    pub fn title(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Reviewer => "reviewer",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    Done,
    Failed,
}

/// One provider invocation, and the agent tree it produced.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRun {
    pub role: RunRole,
    pub provider: ProviderId,
    pub session_id: Option<String>,
    pub root: Agent,
    pub state: State,
    /// Protocol lines that are not conversation. Shown only under `/details`.
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub path: AgentPath,
    /// The provider's own name for this kind of agent, such as `Explore`.
    pub kind: Option<String>,
    pub label: String,
    pub prompt: Option<String>,
    pub model: Option<ModelIdentity>,
    #[serde(default)]
    pub usage: UsageSample,
    /// Distinguishes an explicit zero-token report from absent telemetry.
    #[serde(default)]
    pub usage_reported: bool,
    #[serde(default)]
    pub nodes: Vec<Node>,
    pub state: State,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    /// Whether the transcript draws this agent's insides. Finished sub-agents
    /// collapse to a summary line so a long run stays readable.
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Node {
    Text(String),
    Reasoning(String),
    Tool(ToolCall),
    Interaction(Interaction),
    Agent(Agent),
    /// A file this agent changed, in the order it changed it. Held in the tree
    /// rather than beside it so that a restored conversation still knows what
    /// its turns touched, and so a sub-agent's edits stay its own.
    Edit(FileEdit),
}

/// A question the provider stopped to ask, and what it was told.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Interaction {
    // Flattened, and `answer` defaults, so that a conversation written before
    // answers were recorded still reads back as the question it was.
    #[serde(flatten)]
    pub request: InteractionRequest,
    /// What the user decided, once they decide. `None` while the agent waits.
    ///
    /// Recorded as the words the transcript shows rather than the typed response:
    /// this is the history of a conversation, and "you approved this" is what
    /// there is to remember about it.
    #[serde(default)]
    pub answer: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub call: String,
    pub name: String,
    pub summary: String,
    pub outcome: Option<ToolOutcome>,
}

impl Agent {
    fn new(path: AgentPath, label: String) -> Self {
        Self {
            path,
            kind: None,
            label,
            prompt: None,
            model: None,
            usage: UsageSample::default(),
            usage_reported: false,
            nodes: Vec::new(),
            state: State::Running,
            started_at: Utc::now(),
            finished_at: None,
            collapsed: false,
        }
    }

    /// How long this agent ran, or has been running. A clock that went backwards
    /// between the two stamps reads as no time at all rather than as a negative
    /// duration.
    pub fn elapsed(&self) -> Duration {
        self.finished_at
            .unwrap_or_else(Utc::now)
            .signed_duration_since(self.started_at)
            .to_std()
            .unwrap_or_default()
    }

    /// The agents this one spawned, in order.
    pub fn children(&self) -> impl Iterator<Item = &Agent> {
        self.nodes.iter().filter_map(|node| match node {
            Node::Agent(agent) => Some(agent),
            _ => None,
        })
    }

    /// This agent and every agent beneath it.
    pub fn descendants(&self) -> Vec<&Agent> {
        let mut found = vec![self];
        for child in self.children() {
            found.extend(child.descendants());
        }
        found
    }

    /// The prose this agent produced, without its sub-agents' prose. This is the
    /// agent's answer.
    pub fn text(&self) -> String {
        self.nodes
            .iter()
            .filter_map(|node| match node {
                Node::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    fn finish(&mut self, state: State) {
        if self.state == State::Running {
            self.state = state;
            self.finished_at = Some(Utc::now());
            // A finished sub-agent has said what it had to say; its caller's
            // narrative is what matters now. The root always stays open.
            self.collapsed = !self.path.is_root();
        }
        // A run can end while a sub-agent is still marked running, a tool is
        // still open, or a question is still on screen — the provider may have
        // died mid-flight, or the user may have cancelled it. Nothing should be
        // left spinning, and nothing should still claim to be waiting on a user
        // who will never be asked again.
        for node in &mut self.nodes {
            match node {
                Node::Agent(child) => child.finish(state),
                Node::Tool(tool) => tool.outcome = tool.outcome.or(Some(ToolOutcome::Failed)),
                Node::Interaction(interaction) => {
                    interaction
                        .answer
                        .get_or_insert_with(|| "unanswered".into());
                }
                // An edit already happened, and a text chunk is already said.
                // Neither has an outcome to settle.
                Node::Text(_) | Node::Reasoning(_) | Node::Edit(_) => {}
            }
        }
    }

    /// Every file this agent changed, in order, without its sub-agents'.
    pub fn edits(&self) -> impl Iterator<Item = &FileEdit> {
        self.nodes.iter().filter_map(|node| match node {
            Node::Edit(edit) => Some(edit),
            _ => None,
        })
    }

    fn push_text(&mut self, chunk: &str) {
        match self.nodes.last_mut() {
            Some(Node::Text(text)) => text.push_str(chunk),
            _ => self.nodes.push(Node::Text(chunk.to_owned())),
        }
    }

    fn push_reasoning(&mut self, chunk: &str) {
        match self.nodes.last_mut() {
            Some(Node::Reasoning(text)) => text.push_str(chunk),
            _ => self.nodes.push(Node::Reasoning(chunk.to_owned())),
        }
    }

    /// This agent's own tool call with that id, newest first.
    ///
    /// Sub-agents are not searched: a call id is only unique within the agent
    /// that made it, so reaching into a child could settle the wrong tool.
    fn tool_mut(&mut self, call: &str) -> Option<&mut ToolCall> {
        self.nodes.iter_mut().rev().find_map(|node| match node {
            Node::Tool(tool) if tool.call == call => Some(tool),
            _ => None,
        })
    }

    fn agent_mut(&mut self, path: &AgentPath) -> Option<&mut Agent> {
        let mut agent = self;
        for depth in 1..=path.depth() {
            let prefix = path.prefix(depth);
            agent = agent.nodes.iter_mut().find_map(|node| match node {
                Node::Agent(child) if child.path == prefix => Some(child),
                _ => None,
            })?;
        }
        Some(agent)
    }

    /// The still-unanswered question with that id, wherever in this agent's tree
    /// it was asked.
    fn asking_mut(&mut self, id: &InteractionId) -> Option<&mut Interaction> {
        self.nodes.iter_mut().find_map(|node| match node {
            Node::Interaction(interaction)
                if interaction.request.id == *id && interaction.answer.is_none() =>
            {
                Some(interaction)
            }
            Node::Agent(child) => child.asking_mut(id),
            _ => None,
        })
    }
}

impl AgentRun {
    pub fn new(role: RunRole, provider: ProviderId, model: Option<ModelIdentity>) -> Self {
        let mut root = Agent::new(AgentPath::root(), role.title().to_owned());
        root.model = model;
        Self {
            role,
            provider,
            session_id: None,
            root,
            state: State::Running,
            notes: Vec::new(),
        }
    }

    /// Records what the user told the agent, so the transcript stops saying the
    /// agent is waiting on them.
    ///
    /// Nothing in the provider's stream reports this: the agent simply carries
    /// on, and the question it stopped at would sit there reading "waiting on
    /// you" for the rest of the conversation. The answer is Ducky's own to
    /// remember.
    pub fn answer_interaction(&mut self, id: &InteractionId, answer: String) {
        if let Some(interaction) = self.root.asking_mut(id) {
            interaction.answer = Some(answer);
        }
    }

    /// A turn read back from a provider's own history.
    ///
    /// Providers store what was said, not how it was produced, so a restored run
    /// is prose with no tools, no sub-agents, no tokens and no model. It is
    /// finished by definition, and its clock is meaningless, so it shows neither
    /// a spinner nor a duration.
    pub fn restored(provider: ProviderId, text: String) -> Self {
        let mut run = Self::new(RunRole::Primary, provider, None);
        run.root.nodes.push(Node::Text(text));
        run.root.state = State::Done;
        run.root.finished_at = Some(run.root.started_at);
        run.state = State::Done;
        run
    }

    /// Every agent in this run, the root first.
    pub fn agents(&self) -> Vec<&Agent> {
        self.root.descendants()
    }

    /// Tokens across the whole run. Each agent is counted once, so this is the
    /// run's real cost rather than the root's.
    pub fn usage(&self) -> UsageSample {
        let mut total = UsageSample::default();
        for agent in self.agents() {
            total.input_tokens += agent.usage.input_tokens;
            total.output_tokens += agent.usage.output_tokens;
            total.cache_tokens += agent.usage.cache_tokens;
            total.cost_usd += agent.usage.cost_usd;
        }
        total
    }

    /// Older saved runs predate the presence flag; their nonzero counts still
    /// establish that usage was reported.
    pub fn usage_reported(&self) -> bool {
        self.agents().iter().any(|agent| {
            agent.usage_reported
                || agent.usage.input_tokens > 0
                || agent.usage.output_tokens > 0
                || agent.usage.cache_tokens > 0
        })
    }

    /// Fold one event into the tree.
    ///
    /// Events for an agent Ducky has not heard of are dropped rather than
    /// guessed at: the transcoders announce an agent before its first event, so
    /// an unknown path means a stream Ducky does not understand, and inventing a
    /// parent for it would put a sub-agent's work under the wrong caller.
    pub fn apply(&mut self, event: RunEvent) {
        match event {
            RunEvent::Started { session_id, model } => {
                self.session_id = session_id.or(self.session_id.take());
                if let Some(model) = model {
                    self.root.model = Some(model);
                }
            }
            RunEvent::AgentSpawned {
                path,
                kind,
                label,
                prompt,
                model,
            } => {
                let Some(parent) = path.parent() else { return };
                let inherited = self.root.model.clone();
                let Some(parent) = self.root.agent_mut(&parent) else {
                    return;
                };
                let mut agent = Agent::new(path, label);
                agent.kind = kind;
                agent.prompt = prompt;
                // A sub-agent usually runs on the same model as its caller and
                // says so only once it speaks. Showing the caller's model until
                // then beats showing nothing, and it is corrected on its first
                // message if it differs.
                agent.model = model.or(inherited);
                parent.nodes.push(Node::Agent(agent));
            }
            RunEvent::Text { path, chunk } => {
                if let Some(agent) = self.root.agent_mut(&path) {
                    agent.push_text(&chunk);
                }
            }
            RunEvent::Reasoning { path, chunk } => {
                if let Some(agent) = self.root.agent_mut(&path) {
                    agent.push_reasoning(&chunk);
                }
            }
            RunEvent::ToolStarted {
                path,
                call,
                name,
                summary,
            } => {
                let Some(agent) = self.root.agent_mut(&path) else {
                    return;
                };
                // A call id already open is the same call. A stream that opens one
                // twice is describing one tool in more detail, not two tools, and
                // drawing the second copy is not a cosmetic slip: `ToolFinished`
                // settles only the last match, so the first is left spinning for
                // the rest of the session over work that is already done.
                if let Some(tool) = agent.tool_mut(&call) {
                    tool.name = name;
                    tool.summary = summary;
                    return;
                }
                agent.nodes.push(Node::Tool(ToolCall {
                    call,
                    name,
                    summary,
                    outcome: None,
                }));
            }
            RunEvent::ToolFinished {
                path,
                call,
                outcome,
            } => {
                if let Some(agent) = self.root.agent_mut(&path)
                    && let Some(tool) = agent.tool_mut(&call)
                {
                    tool.outcome = Some(outcome);
                }
            }
            RunEvent::InteractionRequested { path, request } => {
                if let Some(agent) = self.root.agent_mut(&path) {
                    agent.nodes.push(Node::Interaction(Interaction {
                        request,
                        answer: None,
                    }));
                }
            }
            RunEvent::AgentFinished { path } => {
                if let Some(agent) = self.root.agent_mut(&path) {
                    agent.finish(State::Done);
                }
            }
            RunEvent::AgentFailed { path } => {
                if let Some(agent) = self.root.agent_mut(&path) {
                    agent.finish(State::Failed);
                }
            }
            RunEvent::FileEdited { path, edit } => {
                if let Some(agent) = self.root.agent_mut(&path) {
                    agent.nodes.push(Node::Edit(edit));
                }
            }
            RunEvent::Usage { path, sample } => {
                if let Some(agent) = self.root.agent_mut(&path) {
                    agent.usage_reported = true;
                    agent.usage.input_tokens += sample.input_tokens;
                    agent.usage.output_tokens += sample.output_tokens;
                    agent.usage.cache_tokens += sample.cache_tokens;
                    agent.usage.cost_usd += sample.cost_usd;
                }
            }
            RunEvent::Finished {
                success,
                exit_code: _,
            } => {
                let state = if success { State::Done } else { State::Failed };
                self.state = state;
                self.root.finish(state);
            }
            RunEvent::Note(note) => self.notes.push(note),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::interaction::InteractionKind;
    use crate::transcode::transcode_all;

    fn tools(run: &AgentRun) -> Vec<(&str, &str, Option<ToolOutcome>)> {
        run.root
            .nodes
            .iter()
            .filter_map(|node| match node {
                Node::Tool(tool) => Some((tool.name.as_str(), tool.summary.as_str(), tool.outcome)),
                _ => None,
            })
            .collect()
    }

    fn started(call: &str, summary: &str) -> RunEvent {
        RunEvent::ToolStarted {
            path: AgentPath::root(),
            call: call.into(),
            name: "bash".into(),
            summary: summary.into(),
        }
    }

    /// A stream that opens the same call twice is describing one tool in more
    /// detail, not two tools. Pushing a second node put a permanently spinning
    /// copy of every command above its own finished self, because `ToolFinished`
    /// settles only the last match.
    #[test]
    fn a_tool_call_announced_twice_is_still_one_tool_call() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
        run.apply(started("c1", "rm -f doomed"));
        run.apply(started("c1", "rm -f doomed.txt"));
        run.apply(RunEvent::ToolFinished {
            path: AgentPath::root(),
            call: "c1".into(),
            outcome: ToolOutcome::Ok,
        });

        assert_eq!(
            tools(&run),
            vec![("bash", "rm -f doomed.txt", Some(ToolOutcome::Ok))],
            "the later announcement refines the call rather than repeating it"
        );
    }

    #[test]
    fn two_different_calls_are_two_tools() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
        run.apply(started("c1", "ls"));
        run.apply(started("c2", "pwd"));
        assert_eq!(tools(&run).len(), 2);
    }

    fn approval(id: &str) -> RunEvent {
        RunEvent::InteractionRequested {
            path: AgentPath::root(),
            request: InteractionRequest {
                id: InteractionId(id.into()),
                kind: InteractionKind::Approval {
                    title: "Approve command?".into(),
                    detail: "rm -f doomed.txt".into(),
                    allow_session: true,
                },
            },
        }
    }

    fn answers(run: &AgentRun) -> Vec<Option<&str>> {
        run.root
            .nodes
            .iter()
            .filter_map(|node| match node {
                Node::Interaction(interaction) => Some(interaction.answer.as_deref()),
                _ => None,
            })
            .collect()
    }

    /// Nothing in a provider's stream reports what the user said — the agent just
    /// carries on. Without this the question sits in the transcript reading
    /// "waiting on you" for the rest of the session, over a decision that was
    /// made long ago.
    #[test]
    fn an_answered_question_stops_saying_it_is_waiting() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
        run.apply(approval("q1"));
        assert_eq!(answers(&run), vec![None]);

        run.answer_interaction(&InteractionId("q1".into()), "you approved this".into());
        assert_eq!(answers(&run), vec![Some("you approved this")]);
    }

    /// Two questions in one turn are two decisions, and the wrong one must not
    /// pick up the other's answer.
    #[test]
    fn an_answer_settles_only_the_question_it_answers() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
        run.apply(approval("q1"));
        run.apply(approval("q2"));
        run.answer_interaction(&InteractionId("q2".into()), "you declined this".into());
        assert_eq!(answers(&run), vec![None, Some("you declined this")]);
    }

    /// A cancelled turn leaves its question on screen forever otherwise, still
    /// asking a user who will never be asked again.
    #[test]
    fn a_finished_run_leaves_nothing_waiting_or_spinning() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Codex, None);
        run.apply(approval("q1"));
        run.apply(started("c1", "rm -f doomed.txt"));
        run.apply(RunEvent::Finished {
            success: false,
            exit_code: Some(1),
        });

        assert_eq!(run.state, State::Failed);
        assert_eq!(answers(&run), vec![Some("unanswered")]);
        assert_eq!(
            tools(&run)[0].2,
            Some(ToolOutcome::Failed),
            "a tool still open when the run died did not succeed"
        );
    }

    /// The node grew an answer field after conversations had already been written
    /// with it. Those files still have to read back.
    #[test]
    fn a_question_stored_before_answers_were_recorded_still_reads_back() {
        let stored = serde_json::json!({
            "interaction": {
                "id": "q1",
                "kind": {"Approval": {"title": "Approve command?",
                                      "detail": "rm -rf /", "allow_session": true}}
            }
        });
        let node: Node = serde_json::from_value(stored).expect("an older conversation");
        let Node::Interaction(interaction) = node else {
            panic!("a question");
        };
        assert_eq!(interaction.request.id, InteractionId("q1".into()));
        assert_eq!(interaction.answer, None);
    }

    fn claude_run() -> AgentRun {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Claude, None);
        for event in transcode_all(
            ProviderId::Claude,
            include_str!("../../tests/fixtures/streams/claude_subagent.jsonl"),
        ) {
            run.apply(event);
        }
        run
    }

    /// The shape the transcript draws: the primary speaks, delegates to a
    /// sub-agent that does its own work, then speaks again. Previously all of
    /// this arrived as one undifferentiated block of text.
    #[test]
    fn the_recorded_run_becomes_a_primary_with_one_nested_agent() {
        let run = claude_run();

        let shape = run
            .root
            .nodes
            .iter()
            .map(|node| match node {
                Node::Text(_) => "text",
                Node::Reasoning(_) => "reasoning",
                Node::Tool(_) => "tool",
                Node::Interaction(_) => "interaction",
                Node::Agent(_) => "agent",
                Node::Edit(_) => "edit",
            })
            .collect::<Vec<_>>();
        assert_eq!(shape, ["text", "agent", "text"]);

        let explore = run.root.children().next().expect("the Explore agent");
        assert_eq!(explore.kind.as_deref(), Some("Explore"));
        assert_eq!(explore.label, "Find functions in src/");
        assert_eq!(explore.state, State::Done);
        assert!(
            explore
                .prompt
                .as_deref()
                .is_some_and(|prompt| prompt.contains("Search the src/ directory")),
            "the task it was given is kept, to caption it"
        );

        let tools = explore
            .nodes
            .iter()
            .filter(|node| matches!(node, Node::Tool(_)))
            .count();
        assert_eq!(tools, 3, "the Bash and two Reads belong to the sub-agent");
    }

    #[test]
    fn the_primarys_answer_excludes_the_subagents_chatter() {
        let run = claude_run();
        let answer = run.root.text();
        assert!(answer.contains("The Explore agent found three functions"));
        assert!(
            !answer.contains("Search the src/ directory"),
            "the sub-agent's prompt is not the primary's answer"
        );
    }

    /// Tokens are attributed to the agent that spent them, which is what makes
    /// the /agents roster worth reading.
    #[test]
    fn tokens_are_attributed_per_agent_and_the_run_total_is_their_sum() {
        let run = claude_run();
        let explore = run.root.children().next().expect("the Explore agent");

        assert_eq!(explore.usage.output_tokens, 4);
        assert_eq!(run.root.usage.output_tokens, 2);
        assert_eq!(
            run.usage().output_tokens,
            6,
            "the run costs what its agents cost together"
        );
    }

    #[test]
    fn explicit_zero_usage_remains_reported_after_restoring_a_saved_run() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Cursor, None);
        assert!(!run.usage_reported());
        run.apply(RunEvent::Usage {
            path: AgentPath::root(),
            sample: UsageSample::default(),
        });
        let stored = serde_json::to_value(&run).expect("serialize a run");
        let restored: AgentRun = serde_json::from_value(stored).expect("restore a run");
        assert!(restored.usage_reported());
        assert_eq!(restored.usage(), UsageSample::default());
    }

    #[test]
    fn older_saved_usage_without_a_presence_flag_still_counts_as_reported() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Mistral, None);
        let sample = UsageSample {
            input_tokens: 30,
            output_tokens: 7,
            cache_tokens: 12,
            ..UsageSample::default()
        };
        run.apply(RunEvent::Usage {
            path: AgentPath::root(),
            sample: sample.clone(),
        });
        let mut stored = serde_json::to_value(&run).expect("serialize a run");
        stored["root"]
            .as_object_mut()
            .expect("root agent")
            .remove("usage_reported");
        let restored: AgentRun = serde_json::from_value(stored).expect("restore an older run");
        assert!(!restored.root.usage_reported);
        assert!(restored.usage_reported());
        assert_eq!(restored.usage(), sample);
    }

    #[test]
    fn a_finished_subagent_collapses_but_the_primary_stays_open() {
        let run = claude_run();
        assert!(!run.root.collapsed, "the primary's answer is the point");
        assert!(
            run.root.children().all(|agent| agent.collapsed),
            "a finished sub-agent folds down to its summary line"
        );
    }

    /// If the provider dies mid-run, nothing may be left spinning forever.
    #[test]
    fn a_failed_run_stops_every_agent_including_the_ones_still_running() {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Claude, None);
        run.apply(RunEvent::AgentSpawned {
            path: AgentPath::root().child("call_1"),
            kind: Some("Explore".into()),
            label: "look around".into(),
            prompt: None,
            model: None,
        });
        run.apply(RunEvent::Finished {
            success: false,
            exit_code: Some(1),
        });

        assert_eq!(run.state, State::Failed);
        assert!(
            run.agents()
                .iter()
                .all(|agent| agent.state == State::Failed),
            "a dead provider leaves no agent running"
        );
    }

    /// Ducky's reviewer is an agent run like any other, so the roster and the
    /// renderer treat it exactly as they treat a provider's own sub-agent.
    #[test]
    fn the_reviewer_is_just_another_run() {
        let mut review = AgentRun::new(RunRole::Reviewer, ProviderId::Codex, None);
        for event in transcode_all(
            ProviderId::Codex,
            include_str!("../../tests/fixtures/streams/codex_tool.jsonl"),
        ) {
            review.apply(event);
        }
        assert_eq!(review.role, RunRole::Reviewer);
        assert_eq!(review.state, State::Done);
        assert!(review.root.text().contains("pick_provider"));
        assert_eq!(review.agents().len(), 1, "codex has no sub-agents yet");
    }
}
