//! Ducky: subscription-aware orchestration for coding-agent CLIs.
//!
//! The crate is layered, and the layers only point downwards:
//!
//! - [`provider`] runs a coding-agent CLI as a subprocess and reports what it is.
//! - [`transcode`] turns each provider's private wire format into [`agent::event`]s,
//!   and is the only place that knows what a provider's JSON looks like.
//! - [`agent`] is the vocabulary everything above speaks: a run is a tree of
//!   agents, each with its prose, its tool calls, and its sub-agents.
//! - [`routing`] chooses which provider serves a turn; [`trust`] decides whether
//!   it may work in this directory at all.
//! - [`orchestrator`] drives one turn end to end and narrates it as it goes.
//! - [`ui`] renders that narration and owns the terminal. Nothing below it knows
//!   the UI exists.

pub mod agent;
pub mod config;
pub mod confirm;
pub mod doctor;
pub mod history;
pub mod orchestrator;
pub mod provider;
pub mod rewind;
pub mod routing;
pub mod session;
pub mod store;
pub mod transcode;
pub mod trust;
pub mod ui;
pub mod usage;
pub mod worktree;

pub use config::Config;
pub use orchestrator::Orchestrator;
pub use provider::{AgentEvent, AgentOutput, ProviderId, ProviderStatus};
