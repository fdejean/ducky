//! The narration of a provider run, normalized across CLIs.
//!
//! Every provider streams a different wire format, and only some of them expose
//! sub-agents. [`RunEvent`] is the one vocabulary Ducky renders, and
//! [`crate::transcode`] is where each provider's format is translated into it.
//! Nothing above this module parses a provider's JSON.

use crate::{
    agent::interaction::InteractionRequest, provider::metadata::ModelIdentity, usage::UsageSample,
};
use serde::{Deserialize, Serialize};

/// One file an agent changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEdit {
    /// As the provider reported it — usually absolute, occasionally relative to
    /// the working directory. Not resolved here: which one it is is a fact about
    /// the provider, and the reader needs the path it was given.
    pub file: String,
    pub change: FileChange,
}

/// What a provider said it did to a file.
///
/// Kept in the shape the provider reported rather than flattened to one
/// representation, because they are not equally informative and pretending
/// otherwise would mean inventing lines nobody wrote. A [`FileChange::Patch`]
/// knows where it landed; a [`FileChange::Replacement`] does not, and a viewer
/// has to say so rather than guess at line numbers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    /// A unified diff. Codex hands one over already made.
    Patch(String),
    /// A fragment, before and after — Claude's `Edit`, and all it reports. There
    /// are no line numbers here and no surrounding context: where in the file
    /// this landed is not something the provider said.
    Replacement {
        before: String,
        after: String,
    },
    /// The whole file, written at once.
    Written(String),
    Deleted,
}

/// Which agent inside one provider run an event belongs to.
///
/// A sub-agent is spawned by a tool call, so the call identifiers leading to an
/// agent name it: the root agent has an empty path, an agent spawned by call `a`
/// is `[a]`, and one that agent spawns with call `b` is `[a, b]`. Providers
/// report only the immediate parent, so the transcoders resolve the full path.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AgentPath(Vec<String>);

impl AgentPath {
    pub fn root() -> Self {
        Self(Vec::new())
    }

    pub fn child(&self, call: &str) -> Self {
        let mut path = self.0.clone();
        path.push(call.to_owned());
        Self(path)
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// Nesting depth. The root agent is 0, an agent it spawned is 1.
    pub fn depth(&self) -> usize {
        self.0.len()
    }

    /// The call that spawned this agent, or `None` for the root.
    pub fn spawned_by(&self) -> Option<&str> {
        self.0.last().map(String::as_str)
    }

    /// The agent that spawned this one, or `None` for the root.
    pub fn parent(&self) -> Option<Self> {
        (!self.is_root()).then(|| Self(self.0[..self.0.len() - 1].to_vec()))
    }

    /// The ancestor `depth` levels below the root. `prefix(0)` is the root.
    pub fn prefix(&self, depth: usize) -> Self {
        Self(self.0[..depth.min(self.0.len())].to_vec())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcome {
    Ok,
    Failed,
}

/// One step of a run, as it happens.
#[derive(Debug, Clone, PartialEq)]
pub enum RunEvent {
    /// The provider accepted the prompt and named the model and conversation.
    Started {
        session_id: Option<String>,
        model: Option<ModelIdentity>,
    },
    /// A tool call turned out to be an agent: either the provider said so up
    /// front, or the call started receiving events of its own.
    ///
    /// `kind` is the provider's own name for the agent it spawned, such as
    /// Claude's `subagent_type`.
    AgentSpawned {
        path: AgentPath,
        kind: Option<String>,
        label: String,
        prompt: Option<String>,
        model: Option<ModelIdentity>,
    },
    /// Prose from an agent, appended in arrival order. Providers chunk this
    /// differently — a whole message, a content block, or a token — and the
    /// difference is not meaningful to a reader, so it is not modelled.
    Text {
        path: AgentPath,
        chunk: String,
    },
    /// Thinking, kept separate so it can be styled or hidden.
    Reasoning {
        path: AgentPath,
        chunk: String,
    },
    ToolStarted {
        path: AgentPath,
        call: String,
        name: String,
        summary: String,
    },
    ToolFinished {
        path: AgentPath,
        call: String,
        outcome: ToolOutcome,
    },
    /// The provider paused this agent for a human decision. The request is
    /// answered through the matching provider transport, never by parsing UI text.
    InteractionRequested {
        path: AgentPath,
        request: InteractionRequest,
    },
    AgentFinished {
        path: AgentPath,
    },
    /// A child agent failed or was interrupted while its caller may continue.
    AgentFailed {
        path: AgentPath,
    },
    /// An agent changed a file.
    ///
    /// Separate from the tool call that did it: one call may touch several
    /// files, and what a reader wants is the files.
    FileEdited {
        path: AgentPath,
        edit: FileEdit,
    },
    /// Tokens attributed to one agent. Emitted as the provider reports them.
    Usage {
        path: AgentPath,
        sample: UsageSample,
    },
    Finished {
        success: bool,
        exit_code: Option<i32>,
    },
    /// A line the provider wrote to stderr, or one the transcoder could not
    /// interpret. Surfaced only under `/details`.
    Note(String),
}

impl RunEvent {
    /// The agent this event describes, when it describes one.
    pub fn path(&self) -> Option<&AgentPath> {
        match self {
            Self::AgentSpawned { path, .. }
            | Self::Text { path, .. }
            | Self::Reasoning { path, .. }
            | Self::ToolStarted { path, .. }
            | Self::ToolFinished { path, .. }
            | Self::InteractionRequested { path, .. }
            | Self::AgentFinished { path }
            | Self::AgentFailed { path }
            | Self::FileEdited { path, .. }
            | Self::Usage { path, .. } => Some(path),
            Self::Started { .. } | Self::Finished { .. } | Self::Note(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_names_the_calls_that_spawned_the_agent() {
        let root = AgentPath::root();
        assert!(root.is_root());
        assert_eq!(root.depth(), 0);
        assert_eq!(root.spawned_by(), None);

        let explore = root.child("toolu_1");
        assert_eq!(explore.depth(), 1);
        assert_eq!(explore.spawned_by(), Some("toolu_1"));

        let nested = explore.child("toolu_2");
        assert_eq!(nested.depth(), 2);
        assert_eq!(nested.spawned_by(), Some("toolu_2"));
        assert_ne!(nested, explore);
    }
}
