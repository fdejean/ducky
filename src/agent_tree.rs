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

use crate::{
    metadata::ModelIdentity,
    provider::ProviderId,
    run_event::{AgentPath, RunEvent, ToolOutcome},
    usage::UsageSample,
};
use std::time::{Duration, Instant};

/// Why Ducky started this agent. Providers do not know about this distinction;
/// it is Ducky's own orchestration showing through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    Done,
    Failed,
}

/// One provider invocation, and the agent tree it produced.
#[derive(Debug, Clone)]
pub struct AgentRun {
    pub role: RunRole,
    pub provider: ProviderId,
    pub session_id: Option<String>,
    pub root: Agent,
    pub state: State,
    /// Protocol lines that are not conversation. Shown only under `/details`.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Agent {
    pub path: AgentPath,
    /// The provider's own name for this kind of agent, such as `Explore`.
    pub kind: Option<String>,
    pub label: String,
    pub prompt: Option<String>,
    pub model: Option<ModelIdentity>,
    pub usage: UsageSample,
    pub nodes: Vec<Node>,
    pub state: State,
    pub started_at: Instant,
    pub finished_at: Option<Instant>,
    /// Whether the transcript draws this agent's insides. Finished sub-agents
    /// collapse to a summary line so a long run stays readable.
    pub collapsed: bool,
}

#[derive(Debug, Clone)]
pub enum Node {
    Text(String),
    Reasoning(String),
    Tool(ToolCall),
    Agent(Agent),
}

#[derive(Debug, Clone)]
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
            nodes: Vec::new(),
            state: State::Running,
            started_at: Instant::now(),
            finished_at: None,
            collapsed: false,
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.finished_at
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(self.started_at)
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
            self.finished_at = Some(Instant::now());
            // A finished sub-agent has said what it had to say; its caller's
            // narrative is what matters now. The root always stays open.
            self.collapsed = !self.path.is_root();
        }
        // A run can end while a sub-agent is still marked running, if the
        // provider died mid-flight. Nothing should be left spinning.
        for node in &mut self.nodes {
            if let Node::Agent(child) = node {
                child.finish(state);
            }
        }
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
                if let Some(agent) = self.root.agent_mut(&path) {
                    agent.nodes.push(Node::Tool(ToolCall {
                        call,
                        name,
                        summary,
                        outcome: None,
                    }));
                }
            }
            RunEvent::ToolFinished {
                path,
                call,
                outcome,
            } => {
                if let Some(agent) = self.root.agent_mut(&path) {
                    let found = agent.nodes.iter_mut().rev().find_map(|node| match node {
                        Node::Tool(tool) if tool.call == call => Some(tool),
                        _ => None,
                    });
                    if let Some(tool) = found {
                        tool.outcome = Some(outcome);
                    }
                }
            }
            RunEvent::AgentFinished { path } => {
                if let Some(agent) = self.root.agent_mut(&path) {
                    agent.finish(State::Done);
                }
            }
            RunEvent::Usage { path, sample } => {
                if let Some(agent) = self.root.agent_mut(&path) {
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
    use crate::transcode::transcode_all;

    fn claude_run() -> AgentRun {
        let mut run = AgentRun::new(RunRole::Primary, ProviderId::Claude, None);
        for event in transcode_all(
            ProviderId::Claude,
            include_str!("../tests/fixtures/streams/claude_subagent.jsonl"),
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
                Node::Agent(_) => "agent",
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
            include_str!("../tests/fixtures/streams/codex_tool.jsonl"),
        ) {
            review.apply(event);
        }
        assert_eq!(review.role, RunRole::Reviewer);
        assert_eq!(review.state, State::Done);
        assert!(review.root.text().contains("pick_provider"));
        assert_eq!(review.agents().len(), 1, "codex has no sub-agents yet");
    }
}
